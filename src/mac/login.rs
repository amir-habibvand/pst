//! Launch at login, through a LaunchAgent in the user's Library folder.
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

const LABEL: &str = "io.github.amir-habibvand.pst";

fn plist() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(format!("Library/LaunchAgents/{LABEL}.plist")))
}

/// Homebrew's versioned path disappears on upgrade, so use its stable link instead.
fn stable(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some((prefix, rest)) = s.split_once("/Cellar/pst/")
        && let Some((_, tail)) = rest.split_once('/') {
            return format!("{prefix}/opt/pst/{tail}").into();
        }
    path.into()
}

/// The app bundle this program runs from.
pub fn bundle() -> Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let app = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    app.map(stable).context("this copy of pst is not inside Pst.app; build it with scripts/bundle.sh")
}

pub fn enabled() -> bool {
    plist().is_ok_and(|p| p.exists())
}

pub fn set(on: bool) -> Result<()> {
    let path = plist()?;
    if !on {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    let app = bundle()?;
    let app = app.to_str().context("the app's path is not valid text")?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, agent(app)?)?;
    Ok(())
}

fn agent(app: &str) -> Result<String> {
    if app.contains(['<', '>', '&']) {
        bail!("the app's path contains characters that a LaunchAgent cannot hold");
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>/usr/bin/open</string><string>-g</string><string>{app}</string></array>
  <key>RunAtLoad</key><true/>
</dict></plist>
"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homebrew_paths_survive_upgrades() {
        assert_eq!(stable(Path::new("/opt/homebrew/Cellar/pst/1.2/Pst.app")), Path::new("/opt/homebrew/opt/pst/Pst.app"));
        assert_eq!(stable(Path::new("/Applications/Pst.app")), Path::new("/Applications/Pst.app"));
        assert!(agent("/a&b").is_err());
    }
}
