//! Runs the real program, with a folder of its own.
use std::{
    io::Write,
    process::{Command, Stdio},
};

struct Pst(tempfile::TempDir);

impl Pst {
    fn run(&self, args: &[&str], input: &str) -> Result<String, String> {
        let mut c = Command::new(env!("CARGO_BIN_EXE_pst"));
        c.args(args).env("PST_DIR", self.0.path()).env("PST_PASTEBOARD", "pst-cli-test");
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        // The program may end without reading its input.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap().trim_end().to_string();
        if out.status.success() { Ok(text(out.stdout)) } else { Err(text(out.stderr)) }
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_str(&self.run(args, "").unwrap()).unwrap()
    }
}

#[test]
fn secrets_are_shown_only_when_asked_for() {
    let p = Pst(tempfile::tempdir().unwrap());
    // Assembled at run time so that scanners don't flag this file.
    let secret = format!("ghp_{}", "a1".repeat(18));
    let id = p.run(&["add"], &secret).unwrap();
    let file = p.0.path().join("out");
    let file = file.to_str().unwrap();
    for args in [vec!["get"], vec!["get", &id], vec!["transform", "trim", &id], vec!["save", &id, file]] {
        let e = p.run(&args, "").expect_err("should refuse");
        assert!(e.contains("looks like a secret") && !e.contains(&secret), "{args:?}: {e}");
    }
    assert!(!std::path::Path::new(file).exists());
    assert_eq!(p.run(&["get", &id, "--reveal"], "").unwrap(), secret);
    assert_eq!(p.run(&["transform", "trim", &id, "--reveal"], "").unwrap(), secret);
    assert_eq!(p.run(&["transform", "trim"], &secret).unwrap(), secret, "input is not refused");
    for full in [vec![], vec!["--full"]] {
        assert!(!p.run(&[vec!["list", "--json"], full].concat(), "").unwrap().contains(&secret));
    }
}

#[test]
fn json_shows_the_text_of_images_unless_it_is_secret() {
    let p = Pst(tempfile::tempdir().unwrap());
    let id: i64 = p.run(&["add", "--image", "site/icon.png"], "").unwrap().parse().unwrap();
    let mut s = pst::store::Store::open(&p.0.path().join("history.db")).unwrap();
    s.set_ocr(id, "text in the image").unwrap();
    assert_eq!(p.json(&["list", "--json"])[0]["ocr"], "text in the image");
    s.set_sensitive(id).unwrap();
    for args in [vec!["list", "--json"], vec!["list", "--json", "--full"], vec!["search", "--json", "kind:image"]] {
        let v = p.json(&args);
        assert_eq!(v[0]["sensitive"], true);
        assert!(v[0]["ocr"].is_null() && !v.to_string().contains("in the image"), "{v}");
    }
}

#[test]
fn json_shortens_long_texts() {
    let p = Pst(tempfile::tempdir().unwrap());
    let long = "é".repeat(2000);
    p.run(&["add"], &long).unwrap();
    let v = p.json(&["list", "--json"]);
    assert_eq!((v[0]["text"].as_str().unwrap().chars().count(), &v[0]["truncated"]), (500, &true.into()));
    let v = p.json(&["search", "--json", "--full", "é"]);
    assert_eq!((v[0]["text"].as_str().unwrap(), &v[0]["truncated"]), (long.as_str(), &false.into()));
}

#[test]
fn installs_the_skill_for_the_agents_found() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_pst")).args(args).env("HOME", home.path()).output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap())
    };
    let (ok, text) = run(&["skill", "install"]);
    assert!(!ok && text.contains("no AI agent was found"), "{text}");
    for agent in [".claude", ".codex", ".copilot"] {
        std::fs::create_dir(home.path().join(agent)).unwrap();
    }
    let (ok, text) = run(&["skill", "install"]);
    assert!(ok && text.lines().count() == 2, "{text}");
    let claude = home.path().join(".claude/skills/pst/SKILL.md");
    let skill = std::fs::read_to_string(&claude).unwrap();
    assert!(skill.starts_with("---\nname: pst\n"));
    assert_eq!(skill, std::fs::read_to_string(home.path().join(".agents/skills/pst/SKILL.md")).unwrap());
    assert_eq!(run(&["skill"]).1.trim(), skill.trim());
    // An older version is updated. A stranger is not touched.
    std::fs::write(&claude, format!("{skill}old")).unwrap();
    assert!(run(&["skill", "install"]).0);
    assert_eq!(std::fs::read_to_string(&claude).unwrap(), skill);
    std::fs::write(&claude, "mine").unwrap();
    assert!(!run(&["skill", "install"]).0);
    assert_eq!(std::fs::read_to_string(&claude).unwrap(), "mine");
    let other = home.path().join("other");
    assert!(run(&["skill", "install", "--to", other.to_str().unwrap()]).0 && other.join("pst/SKILL.md").exists());
}
