//! Built-in text transforms, user scripts, and running them safely.
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

/// `(id, label)` of every built-in transform.
pub const BUILT_IN: &[(&str, &str)] = &[
    ("upper", "UPPERCASE"),
    ("lower", "lowercase"),
    ("title", "Title Case"),
    ("snake", "snake_case"),
    ("camel", "camelCase"),
    ("trim", "Trim Whitespace"),
    ("single-line", "Join Lines"),
    ("sort", "Sort Lines"),
    ("unique", "Remove Duplicate Lines"),
    ("json", "Format JSON"),
    ("json-min", "Minify JSON"),
    ("base64", "Base64 Encode"),
    ("unbase64", "Base64 Decode"),
    ("url", "URL Encode"),
    ("unurl", "URL Decode"),
];

fn words(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in text.chars() {
        if (!c.is_alphanumeric() || (c.is_uppercase() && prev_lower))
            && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        }
        prev_lower = c.is_lowercase() || c.is_numeric();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn capitalize(w: &str) -> String {
    let mut c = w.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

pub fn apply(id: &str, text: &str) -> Result<String> {
    Ok(match id {
        "upper" => text.to_uppercase(),
        "lower" => text.to_lowercase(),
        "title" => text.split_inclusive(char::is_whitespace).map(|w| capitalize(&w.to_lowercase())).collect(),
        "snake" => words(text).join("_"),
        "camel" => words(text).iter().enumerate().map(|(i, w)| if i == 0 { w.clone() } else { capitalize(w) }).collect(),
        "trim" => text.trim().lines().map(str::trim_end).collect::<Vec<_>>().join("\n"),
        "single-line" => text.split_whitespace().collect::<Vec<_>>().join(" "),
        "sort" => {
            let mut l: Vec<_> = text.lines().collect();
            l.sort_by_key(|s| s.to_lowercase());
            l.join("\n")
        }
        "unique" => {
            let mut seen = std::collections::HashSet::new();
            text.lines().filter(|l| seen.insert(*l)).collect::<Vec<_>>().join("\n")
        }
        "json" => serde_json::to_string_pretty(&json(text)?)?,
        "json-min" => json(text)?.to_string(),
        "base64" => B64.encode(text),
        "unbase64" => String::from_utf8(B64.decode(text.trim()).context("not valid Base64")?)
            .context("the decoded data is not text")?,
        "url" => text
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect(),
        "unurl" => {
            let b = text.as_bytes();
            let (mut out, mut i) = (vec![], 0);
            while i < b.len() {
                let pair = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().filter(|p| p.iter().all(u8::is_ascii_hexdigit));
                match pair.and_then(|p| std::str::from_utf8(p).ok()).and_then(|p| u8::from_str_radix(p, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b[i]);
                        i += 1;
                    }
                }
            }
            String::from_utf8(out).context("the decoded data is not text")?
        }
        _ => bail!("unknown transform {id:?}"),
    })
}

fn json(text: &str) -> Result<serde_json::Value> {
    serde_json::from_str(text).context("not valid JSON")
}

/// Executable files in the scripts folder, by name.
pub fn scripts() -> Result<Vec<(String, PathBuf)>> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = vec![];
    for e in std::fs::read_dir(crate::config::scripts_dir()?)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let run = std::fs::metadata(e.path()).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        if run && !name.starts_with('.') {
            out.push((name, e.path()));
        }
    }
    out.sort();
    Ok(out)
}

pub fn run_script(name: &str, text: &str) -> Result<String> {
    let (_, path) = scripts()?.into_iter().find(|(n, _)| n == name).ok_or_else(|| anyhow!("no script named {name:?}"))?;
    pipe(Command::new(path), text, Duration::from_secs(10))
}

/// Runs a shell command with `text` on standard input. The text is never part of the command.
pub fn run_shell(command: &str, text: &str) -> Result<String> {
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(command);
    pipe(c, text, Duration::from_secs(10))
}

fn pipe(mut cmd: Command, text: &str, limit: Duration) -> Result<String> {
    use std::os::unix::process::CommandExt;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .context("cannot start the command")?;
    let (mut stdin, stdout, stderr) =
        (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let input = text.to_owned();
    // Separate threads, so that a full pipe cannot block either side.
    std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let (out, err) = (reader(stdout), reader(stderr));
    let end = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() > end {
            // The whole group, so that children of the shell stop too.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            child.wait()?;
            bail!("the command took longer than {} seconds", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        let msg = String::from_utf8_lossy(&collect(&err, end)?).trim().to_owned();
        bail!("the command failed ({status}): {msg}");
    }
    String::from_utf8(collect(&out, end)?).context("the output is not text")
}

/// Passes on what a command writes, piece by piece.
fn reader(mut from: impl Read + Send + 'static) -> Receiver<std::io::Result<Vec<u8>>> {
    let (sender, pieces) = channel();
    std::thread::spawn(move || {
        let mut b = vec![0; 1 << 16];
        loop {
            let piece = match from.read(&mut b) {
                Ok(0) => return,
                Ok(n) => Ok(b[..n].to_vec()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => Err(e),
            };
            let failed = piece.is_err();
            // Goes on when nobody listens anymore, because a program that was left running may still write.
            let _ = sender.send(piece);
            if failed {
                return;
            }
        }
    });
    pieces
}

/// The output of a command that has ended. A program that it left running can keep the output open,
/// so this stops at the first pause.
fn collect(pieces: &Receiver<std::io::Result<Vec<u8>>>, end: Instant) -> Result<Vec<u8>> {
    const PAUSE: Duration = Duration::from_millis(500);
    let mut out = vec![];
    loop {
        match pieces.recv_timeout(PAUSE) {
            Ok(piece) => out.extend(piece.context("cannot read the output")?),
            Err(_) => return Ok(out),
        }
        if Instant::now() > end + PAUSE {
            bail!("the command did not stop writing");
        }
    }
}

/// Fills in `{date}`, `{time}`, `{datetime}` and `{clipboard}`.
pub fn expand_snippet(body: &str, clipboard: &str) -> String {
    let now = chrono::Local::now();
    // The clipboard goes last so that placeholders inside it stay as they are.
    body.replace("{datetime}", &now.format("%Y-%m-%d %H:%M").to_string())
        .replace("{date}", &now.format("%Y-%m-%d").to_string())
        .replace("{time}", &now.format("%H:%M").to_string())
        .replace("{clipboard}", clipboard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_ins() {
        let t = |id: &str, s: &str| apply(id, s).unwrap();
        assert_eq!(t("title", "hello wORLD"), "Hello World");
        assert_eq!(t("snake", "helloWorld fooBar-baz"), "hello_world_foo_bar_baz");
        assert_eq!(t("camel", "hello_world again"), "helloWorldAgain");
        assert_eq!(t("trim", "  a  \nb  \n"), "a\nb");
        assert_eq!(t("unique", "a\nb\na"), "a\nb");
        assert_eq!(t("json-min", "{ \"b\": 1, \"a\": [1, 2] }"), "{\"b\":1,\"a\":[1,2]}");
        assert!(apply("json", "nope").is_err());
        for s in ["a b&c/é سلام", "100%", "%zz%4", "%+1"] {
            assert_eq!(t("unurl", &t("url", s)), s);
            assert_eq!(t("unbase64", &t("base64", s)), s);
        }
        assert_eq!(t("unurl", "100%é"), "100%é");
        for (id, _) in BUILT_IN {
            assert!(apply(id, "[1]").is_ok() || *id == "unbase64", "{id}");
        }
    }

    #[test]
    fn commands() {
        let big = "x".repeat(1 << 20);
        assert_eq!(run_shell("cat", &big).unwrap(), big);
        assert_eq!(run_shell("echo hi", &big).unwrap(), "hi\n");
        assert!(run_shell("echo no >&2; exit 3", "").unwrap_err().to_string().contains("no"));
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 30; true"]);
        let start = Instant::now();
        assert!(pipe(slow, "", Duration::from_millis(100)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        // A program that is left running does not hold up the result.
        let start = Instant::now();
        assert_eq!(run_shell("sleep 20 & echo hi", "").unwrap(), "hi\n");
        assert!(run_shell("sleep 20 & echo no >&2; exit 3", "").unwrap_err().to_string().contains("no"));
        let mut endless = Command::new("/bin/sh");
        endless.args(["-c", "(while sleep 0.05; do echo x; done) & P=$!; (sleep 3; kill $P) >/dev/null 2>&1 & exit 0"]);
        assert!(pipe(endless, "", Duration::from_millis(300)).is_err());
        assert!(start.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn snippets_do_not_expand_the_clipboard() {
        assert_eq!(expand_snippet("<{clipboard}>", "{date}"), "<{date}>");
    }
}
