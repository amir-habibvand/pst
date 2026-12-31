//! The guide for AI agents, which is part of the program so that it matches its commands.
use crate::mac::login;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

const NAME: &str = "pst";
pub const TEXT: &str = include_str!("../skills/pst/SKILL.md");
/// Tells this skill from others with the same name.
const MARK: &str = "amir-habibvand/tap/pst";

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

fn home() -> Result<PathBuf> {
    Ok(std::env::var_os("HOME").context("HOME is not set")?.into())
}

/// The places for the skill: in `folder`, or else for every agent found.
fn places(folder: Option<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut out = match folder {
        Some(f) => vec![f],
        None => {
            let home = home()?;
            AGENTS.iter().filter(|a| home.join(a.0).is_dir()).map(|a| home.join(a.1)).collect()
        }
    };
    out.dedup();
    Ok(out.into_iter().map(|f| f.join(NAME)).collect())
}

/// The skill inside the app, by a path that stays the same when Homebrew upgrades it.
fn source() -> Result<PathBuf> {
    let dir = login::bundle().context("there is no app to link to; use --copy")?.join("Contents/Resources/skills").join(NAME);
    if !dir.join("SKILL.md").is_file() {
        bail!("{} is missing; use --copy", dir.display());
    }
    Ok(dir)
}

/// Whether `place` holds this skill, and nothing else.
fn ours(place: &Path) -> bool {
    match std::fs::read_to_string(place.join("SKILL.md")) {
        Ok(t) => t.contains(MARK) && (place.is_symlink() || std::fs::read_dir(place).is_ok_and(|d| d.count() == 1)),
        // A link that is left over from an app that is gone.
        Err(_) => std::fs::read_link(place).is_ok_and(|t| t.ends_with(Path::new("Contents/Resources/skills").join(NAME))),
    }
}

/// Removes a link, but not what it points to, or a copy.
fn clear(place: &Path) -> Result<()> {
    let done = if place.is_symlink() {
        std::fs::remove_file(place)
    } else {
        std::fs::remove_file(place.join("SKILL.md")).and_then(|_| std::fs::remove_dir(place))
    };
    done.with_context(|| format!("cannot remove {}", place.display()))
}

/// Links the skill into `folder`, or else for every agent found, so that it is updated with the app.
/// With `copy`, writes a file of its own instead. Returns the places.
pub fn install(folder: Option<PathBuf>, copy: bool) -> Result<Vec<PathBuf>> {
    let places = places(folder)?;
    if places.is_empty() {
        bail!("no AI agent was found; name its skills folder with `pst skill install --to <folder>`");
    }
    let source = if copy { None } else { Some(source()?) };
    // Checks everything before changing anything.
    for p in &places {
        let there = p.is_symlink() || p.exists();
        if there && !ours(p) {
            bail!("{} is a different skill, so nothing was changed", p.display());
        }
        if there && !p.is_symlink() && std::fs::read_to_string(p.join("SKILL.md"))? != TEXT {
            bail!("{} is a copy that may have your changes, so nothing was changed; `pst skill remove` deletes it", p.display());
        }
    }
    for p in &places {
        if p.is_symlink() || p.exists() {
            clear(p)?;
        }
        let write = || match &source {
            Some(s) => std::fs::create_dir_all(p.parent().unwrap_or(p)).and_then(|_| std::os::unix::fs::symlink(s, p)),
            None => std::fs::create_dir_all(p).and_then(|_| std::fs::write(p.join("SKILL.md"), TEXT)),
        };
        write().with_context(|| format!("cannot write {}", p.display()))?;
    }
    Ok(places)
}

/// Removes the skill from `folder`, or else from every agent, and returns the places.
pub fn remove(folder: Option<PathBuf>) -> Result<Vec<PathBuf>> {
    let places: Vec<_> = places(folder)?.into_iter().filter(|p| ours(p)).collect();
    if places.is_empty() {
        bail!("the skill is not installed");
    }
    places.iter().try_for_each(|p| clear(p))?;
    Ok(places)
}

/// Whether the skill is installed for at least one agent.
pub fn installed() -> bool {
    places(None).is_ok_and(|all| all.iter().any(|p| ours(p)))
}
