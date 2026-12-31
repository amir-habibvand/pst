//! The guide for AI agents, which is part of the program so that it matches its commands.
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

const NAME: &str = "pst";
pub const TEXT: &str = include_str!("../skills/pst/SKILL.md");

/// Where agents look for a user's skills, by the folder that shows that the agent is used.
const AGENTS: [(&str, &str); 6] = [
    (".claude", ".claude/skills"),
    (".cursor", ".cursor/skills"),
    (".gemini", ".gemini/skills"),
    // The shared folder, which Codex and GitHub Copilot read.
    (".codex", ".agents/skills"),
    (".copilot", ".agents/skills"),
    (".agents", ".agents/skills"),
];

fn folders(home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<_> = AGENTS.iter().filter(|a| home.join(a.0).is_dir()).map(|a| home.join(a.1)).collect();
    out.dedup();
    out
}

/// Writes the skill into `folder`, or else for every agent found, and returns the files.
pub fn install(folder: Option<PathBuf>) -> Result<Vec<PathBuf>> {
    let folders = match folder {
        Some(f) => vec![f],
        None => folders(Path::new(&std::env::var_os("HOME").context("HOME is not set")?)),
    };
    if folders.is_empty() {
        bail!("no AI agent was found; name its skills folder with `pst skill install --to <folder>`");
    }
    let mut files = vec![];
    for f in folders {
        let file = f.join(NAME).join("SKILL.md");
        // An older version is replaced, but not another skill that has the same name by chance.
        if std::fs::read_to_string(&file).is_ok_and(|t| !t.contains("amir-habibvand/tap/pst")) {
            bail!("{} is a different skill, so it was left alone", file.display());
        }
        let write = || std::fs::create_dir_all(f.join(NAME)).and_then(|_| std::fs::write(&file, TEXT));
        write().with_context(|| format!("cannot write {}", file.display()))?;
        files.push(file);
    }
    Ok(files)
}
