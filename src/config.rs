//! User configuration: a TOML file that is created with comments on first use.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

pub const DEFAULT_CONFIG: &str = include_str!("default_config.toml");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub hotkey: String,
    pub sequence_hotkey: String,
    pub paste_automatically: bool,
    pub max_items: usize,
    pub max_age_days: u32,
    pub max_item_mb: usize,
    pub capture_images: bool,
    pub capture_files: bool,
    pub capture_rich_text: bool,
    pub ocr: bool,
    pub ignore_apps: Vec<String>,
    pub ignore_patterns: Vec<String>,
    pub secrets: SecretPolicy,
    pub secret_expiry_minutes: u32,
    pub hooks: Vec<Hook>,
    pub ai: Ai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretPolicy {
    Off,
    Mask,
    Skip,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hook {
    /// Regex the copied text must match. Empty means everything.
    #[serde(default)]
    pub matches: String,
    /// Bundle ID of the source app. Empty means any app.
    #[serde(default)]
    pub app: String,
    /// Shell command. The copied text arrives on standard input.
    pub run: String,
    /// Store the command's output in place of the copied text.
    #[serde(default)]
    pub replace: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ai {
    pub enabled: bool,
    pub url: String,
    /// A model that Ollama has downloaded. Empty means the first one it lists.
    pub model: String,
    pub actions: Vec<AiAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiAction {
    pub name: String,
    pub prompt: String,
}

impl Default for Ai {
    fn default() -> Self {
        let a = |name: &str, prompt: &str| AiAction { name: name.into(), prompt: prompt.into() };
        Self {
            enabled: false,
            url: "http://127.0.0.1:11434".into(),
            model: "gemma4:12b".into(),
            actions: vec![
                a("Fix grammar", "Correct the spelling and grammar. Keep the language, tone and formatting."),
                a("Summarize", "Summarize the text in a few short sentences, in its own language."),
                a("Translate to English", "Translate the text into natural English."),
                a("Explain", "Explain briefly what this text or code means or does."),
            ],
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "ctrl+shift+v".into(),
            sequence_hotkey: "ctrl+shift+b".into(),
            paste_automatically: false,
            max_items: 1000,
            max_age_days: 30,
            max_item_mb: 20,
            capture_images: true,
            capture_files: true,
            capture_rich_text: true,
            ocr: true,
            ignore_apps: vec![
                "com.apple.keychainaccess".into(),
                "com.apple.Passwords".into(),
                "com.1password.1password".into(),
                "com.agilebits.onepassword7".into(),
                "com.bitwarden.desktop".into(),
                "org.keepassxc.keepassxc".into(),
            ],
            ignore_patterns: vec![],
            secrets: SecretPolicy::Mask,
            secret_expiry_minutes: 10,
            hooks: vec![],
            ai: Ai::default(),
        }
    }
}

/// Directory that holds the database, config and scripts. `PST_DIR` overrides it.
pub fn data_dir() -> Result<PathBuf> {
    let dir = match std::env::var_os("PST_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
            .join("Library/Application Support/Pst"),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    restrict(&dir, 0o700)?;
    Ok(dir)
}

/// Limits access to the current user.
pub fn restrict(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

pub fn config_path() -> Result<PathBuf> {
    let path = data_dir()?.join("config.toml");
    if !path.exists() {
        std::fs::write(&path, DEFAULT_CONFIG)?;
    }
    Ok(path)
}

pub fn scripts_dir() -> Result<PathBuf> {
    let dir = data_dir()?.join("scripts");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let c: Self = toml::from_str(text)?;
        for p in c.ignore_patterns.iter().chain(c.hooks.iter().map(|h| &h.matches)) {
            regex::Regex::new(p).with_context(|| format!("invalid pattern {p:?} in config"))?;
        }
        Ok(c)
    }

    pub fn load() -> Result<Self> {
        let path = config_path()?;
        Self::parse(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("cannot read {}", path.display()))
    }
}

/// Every setting with its current value, in the order of the shipped file.
pub fn table(c: &Config) -> toml::Table {
    toml::Table::try_from(c).expect("settings are plain values")
}

/// Looks up a setting such as `max_items` or `ai.model`.
pub fn get(c: &Config, key: &str) -> Result<toml::Value> {
    let mut v = toml::Value::Table(table(c));
    for part in key.split('.') {
        v = v.get(part).with_context(|| format!("there is no setting named {key:?}"))?.clone();
    }
    Ok(v)
}

/// Changes one setting in the file and keeps its comments. Lists take any number of values.
pub fn set(key: &str, values: &[String]) -> Result<()> {
    edit(|doc| set_in(doc, key, values))
}

fn set_in(doc: &mut DocumentMut, key: &str, values: &[String]) -> Result<()> {
    let one = || match values {
        [v] => Ok(v.trim()),
        _ => bail!("{key} takes one value"),
    };
    // The built-in default shows which type a setting has.
    let mut new = match get(&Config::default(), key)? {
        _ if ["hooks", "ai.actions"].contains(&key) => bail!("use `pst hook` and `pst action` for these"),
        toml::Value::Table(_) => bail!("{key} is a group; name one setting in it, such as ai.model"),
        toml::Value::Boolean(_) => value(match one()?.to_lowercase().as_str() {
            "true" | "on" | "yes" => true,
            "false" | "off" | "no" => false,
            _ => bail!("{key} is either on or off"),
        }),
        toml::Value::Integer(_) => value(i64::from(one()?.parse::<u32>().with_context(|| format!("{key} is a whole number"))?)),
        toml::Value::Array(_) => value(values.iter().map(String::as_str).collect::<toml_edit::Array>()),
        _ => value(one()?),
    };
    let (table, name) = match key.split_once('.') {
        Some((t, n)) => (doc.entry(t).or_insert(Item::Table(Table::new())).as_table_like_mut().context("unexpected settings file")?, n),
        None => (doc.as_table_mut() as &mut dyn toml_edit::TableLike, key),
    };
    match table.get_mut(name) {
        Some(old) => {
            if let (Some(o), Some(n)) = (old.as_value(), new.as_value_mut()) {
                *n.decor_mut() = o.decor().clone();
            }
            // In place, because inserting again would drop the comment above the key.
            *old = new;
        }
        None => drop(table.insert(name, new)),
    }
    Ok(())
}

pub fn set_actions(actions: &[AiAction]) -> Result<()> {
    edit(|doc| set_actions_in(doc, actions))
}

fn set_actions_in(doc: &mut DocumentMut, actions: &[AiAction]) -> Result<()> {
    let ai = doc.entry("ai").or_insert(Item::Table(Table::new())).as_table_like_mut().context("unexpected settings file")?;
    // An empty list has to be written out, because a missing one means the default actions.
    let list = if actions.is_empty() { value(toml_edit::Array::new()) } else { tables(actions)? };
    ai.insert("actions", list);
    Ok(())
}

pub fn set_hooks(hooks: &[Hook]) -> Result<()> {
    edit(|doc| {
        doc.insert("hooks", tables(hooks)?);
        Ok(())
    })
}

fn tables<T: Serialize>(rows: &[T]) -> Result<Item> {
    let mut all = ArrayOfTables::new();
    for r in rows {
        let mut t = toml_edit::ser::to_document(r)?.as_table().clone();
        t.set_position(None);
        t.decor_mut().set_prefix("\n");
        all.push(t);
    }
    Ok(Item::ArrayOfTables(all))
}

/// Applies a change to the file, unless the result would not be valid.
fn edit(change: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
    // Follows a link, for people who keep their settings in another folder.
    let path = std::fs::canonicalize(config_path()?)?;
    let mut doc: DocumentMut = std::fs::read_to_string(&path)?.parse().with_context(|| format!("cannot read {}", path.display()))?;
    change(&mut doc)?;
    let text = doc.to_string();
    Config::parse(&text)?.check()?;
    let tmp = path.with_extension("toml.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Replaces the file with the defaults and returns where the old one was saved.
pub fn reset() -> Result<PathBuf> {
    let path = config_path()?;
    let old = path.with_extension("toml.old");
    std::fs::copy(&path, &old)?;
    std::fs::write(std::fs::canonicalize(&path)?, DEFAULT_CONFIG)?;
    Ok(old)
}

impl Config {
    /// Catches values that are valid TOML but would break something.
    fn check(&self) -> Result<()> {
        use global_hotkey::hotkey::HotKey;
        let parse = |k: &str| k.parse::<HotKey>().with_context(|| format!("{k:?} is not a hotkey; write it like ctrl+shift+v"));
        if parse(&self.hotkey)? == parse(&self.sequence_hotkey)? {
            bail!("the two hotkeys must differ");
        }
        if self.max_items == 0 || self.max_item_mb == 0 {
            bail!("max_items and max_item_mb must be at least 1");
        }
        crate::ai::check_url(&self.ai.url)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_file_matches_built_in_defaults() {
        let parsed = Config::parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(format!("{parsed:?}"), format!("{:?}", Config::default()));
    }

    #[test]
    fn rejects_typos_and_bad_patterns() {
        assert!(Config::parse("max_itemz = 3").is_err());
        assert!(Config::parse("ignore_patterns = ['(']").is_err());
    }

    fn changed(f: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<(String, Config)> {
        let mut doc: DocumentMut = DEFAULT_CONFIG.parse()?;
        f(&mut doc)?;
        let c = Config::parse(&doc.to_string())?;
        c.check()?;
        Ok((doc.to_string(), c))
    }

    fn with(key: &str, v: &[&str]) -> Result<(String, Config)> {
        changed(|d| set_in(d, key, &v.iter().map(|s| s.to_string()).collect::<Vec<_>>()))
    }

    #[test]
    fn changes_one_setting_and_keeps_comments() {
        let (text, c) = with("max_items", &["50"]).unwrap();
        assert_eq!(c.max_items, 50);
        assert!(text.contains("max_items = 50                   # pinned items"), "{text}");
        assert_eq!(text.lines().count(), DEFAULT_CONFIG.lines().count());
        assert!(with("ai.enabled", &["on"]).unwrap().1.ai.enabled);
        assert_eq!(with("ignore_apps", &["a", "b"]).unwrap().1.ignore_apps, ["a", "b"]);
        assert!(with("ignore_apps", &[]).unwrap().1.ignore_apps.is_empty());
        assert_eq!(with("secrets", &["skip"]).unwrap().1.secrets, SecretPolicy::Skip);
    }

    #[test]
    fn refuses_bad_values() {
        for (k, v) in [
            ("max_items", "0"), ("max_items", "-1"), ("max_items", "many"), ("ocr", "maybe"), ("secrets", "hide"), ("nope", "1"),
            ("ai", "x"), ("hooks", "x"), ("hotkey", "ctrl+nope"), ("hotkey", "ctrl+shift+b"), ("ignore_patterns", "("),
            ("ai.url", "http://example.com"),
        ] {
            assert!(with(k, &[v]).is_err(), "{k} = {v}");
        }
    }

    #[test]
    fn writes_tables() {
        let a = AiAction { name: "Shout".into(), prompt: "Line one\n\"two\"".into() };
        let (text, c) = changed(|d| set_actions_in(d, std::slice::from_ref(&a))).unwrap();
        assert_eq!((c.ai.actions.len(), &c.ai.actions[0].prompt), (1, &a.prompt), "{text}");
        assert!(changed(|d| set_actions_in(d, &[])).unwrap().1.ai.actions.is_empty());
        let h = Hook { matches: "^a".into(), app: String::new(), run: "cat".into(), replace: true };
        let (text, c) = changed(|d| { d.insert("hooks", tables(&[h.clone(), h])?); Ok(()) }).unwrap();
        assert_eq!(c.hooks.len(), 2, "{text}");
        assert_eq!(c.ai.actions.len(), 4);
    }
}
