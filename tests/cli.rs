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

/// Homebrew's folders: each version in a folder of its own, and a link to the current one.
#[test]
fn the_skill_follows_upgrades() {
    use std::{fs, os::unix::fs::symlink, path::Path};
    let (brew, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let real = fs::read_to_string("skills/pst/SKILL.md").unwrap();
    let app = |version: &str| brew.path().join(format!("Cellar/pst/{version}/Pst.app/Contents"));
    let use_version = |version: &str| {
        fs::create_dir_all(app(version).join("MacOS")).unwrap();
        fs::create_dir_all(app(version).join("Resources/skills/pst")).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_pst"), app(version).join("MacOS/Pst")).unwrap();
        fs::write(app(version).join("Resources/skills/pst/SKILL.md"), format!("{real}{version}")).unwrap();
        fs::create_dir_all(brew.path().join("opt")).unwrap();
        let _ = fs::remove_file(brew.path().join("opt/pst"));
        symlink(brew.path().join("Cellar/pst").join(version), brew.path().join("opt/pst")).unwrap();
    };
    let run = |program: &Path, args: &[&str]| {
        let out = Command::new(program).arg("skill").args(args).env("HOME", home.path()).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
        if out.status.success() { Ok(text) } else { Err(text) }
    };
    use_version("1");
    let one = app("1").join("MacOS/Pst");
    assert!(run(&one, &["install"]).unwrap_err().contains("no AI agent was found"));
    for agent in [".claude", ".codex", ".copilot"] {
        fs::create_dir(home.path().join(agent)).unwrap();
    }
    let (claude, shared) = (home.path().join(".claude/skills/pst"), home.path().join(".agents/skills/pst"));
    let read = |p: &Path| fs::read_to_string(p.join("SKILL.md")).unwrap();
    assert_eq!(run(&one, &["install"]).unwrap().lines().count(), 2);
    assert!(read(&claude).ends_with('1') && read(&shared).ends_with('1'));

    // An upgrade, which deletes the old version.
    use_version("2");
    fs::remove_dir_all(brew.path().join("Cellar/pst/1")).unwrap();
    assert!(read(&claude).ends_with('2') && read(&shared).ends_with('2'));
    let two = app("2").join("MacOS/Pst");
    run(&two, &["install"]).unwrap();

    // Removing takes away the links, and nothing in the app.
    run(&two, &["remove"]).unwrap();
    assert!(!claude.is_symlink() && !shared.is_symlink());
    assert!(app("2").join("Resources/skills/pst/SKILL.md").exists());
    assert!(run(&two, &["remove"]).unwrap_err().contains("not installed"));

    // A link is left over when the app is uninstalled first.
    run(&two, &["install"]).unwrap();
    let plain = Path::new(env!("CARGO_BIN_EXE_pst"));
    fs::remove_dir_all(brew.path().join("Cellar")).unwrap();
    assert!(claude.is_symlink() && !claude.exists());
    run(plain, &["remove"]).unwrap();
    assert!(!claude.is_symlink());

    // Without an app there is nothing to link to.
    assert!(run(plain, &["install"]).unwrap_err().contains("--copy"));
    run(plain, &["install", "--copy"]).unwrap();
    assert_eq!(read(&claude), real);
    // Changes by the user, and strangers, are not touched. Neither is anything else then.
    fs::write(claude.join("SKILL.md"), format!("{real}mine")).unwrap();
    assert!(run(plain, &["install", "--copy"]).unwrap_err().contains("your changes"));
    fs::write(claude.join("SKILL.md"), "stranger").unwrap();
    assert!(run(plain, &["install", "--copy"]).unwrap_err().contains("different skill"));
    run(plain, &["remove"]).unwrap();
    assert!(read(&claude) == "stranger" && !shared.exists());

    let other = home.path().join("other");
    run(plain, &["install", "--copy", "--to", other.to_str().unwrap()]).unwrap();
    assert_eq!(read(&other.join("pst")), real);
    run(plain, &["remove", "--from", other.to_str().unwrap()]).unwrap();
    assert!(!other.join("pst").exists());
    assert_eq!(run(plain, &[]).unwrap().trim(), real.trim());
}

#[test]
fn status_for_scripts() {
    let p = Pst(tempfile::tempdir().unwrap());
    let id = p.run(&["add"], "x").unwrap();
    let v = p.json(&["status", "--json"]);
    assert_eq!((&v["running"], &v["recording"], &v["items"], &v["ai"]), (&false.into(), &true.into(), &1.into(), &serde_json::Value::Null));
    p.run(&["rm", &id], "").unwrap();
    p.run(&["pause"], "").unwrap();
    let v = p.json(&["status", "--json"]);
    assert_eq!((&v["recording"], &v["items"]), (&false.into(), &0.into()));
}
