//! Sync through a shared folder, such as iCloud Drive, Dropbox or Syncthing.
//!
//! Every item is one file, encrypted with a key derived from a passphrase, so
//! the folder's host sees only sizes and times. Secrets, file references, pins
//! and collections stay on the device.
use crate::{
    crypto::{self, Key, keychain},
    store::{Kind, NewItem, Store},
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

const KEY: &str = "sync";
const MAX_FILE: u64 = 64 << 20;

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    salt: String,
    check: String,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    kind: Kind,
    text: String,
    created: i64,
    reps: Vec<(String, String)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub sent: usize,
    pub received: usize,
    pub failed: usize,
}

/// Joins or creates the shared folder.
pub fn setup(store: &Store, folder: &Path, passphrase: &str) -> Result<()> {
    if passphrase.chars().count() < 10 {
        bail!("use a passphrase of at least 10 characters");
    }
    let folder = std::fs::canonicalize(folder).with_context(|| format!("{} does not exist", folder.display()))?;
    let path = folder.join("pst-sync.json");
    let key = match std::fs::read(&path) {
        Ok(b) => {
            let h: Header = serde_json::from_slice(&b).context("the sync folder's header is damaged")?;
            if h.version != 1 {
                bail!("this sync folder needs a newer version of Pst");
            }
            let key = crypto::derive(passphrase, &B64.decode(&h.salt)?)?;
            crypto::open(&key, b"check", &B64.decode(&h.check)?).ok().context("the passphrase does not match this sync folder")?;
            key
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let salt = crypto::random::<16>()?;
            let key = crypto::derive(passphrase, &salt)?;
            let check = B64.encode(crypto::seal(&key, b"check", b"pst")?);
            write(&path, &serde_json::to_vec_pretty(&Header { version: 1, salt: B64.encode(salt), check })?)?;
            key
        }
        Err(e) => return Err(e).context("cannot read the sync folder"),
    };
    keychain::set(KEY, &key)?;
    store.forget_sync()?;
    store.set_meta("sync_folder", Some(folder.to_str().context("the folder name is not valid text")?))
}

pub fn folder(store: &Store) -> Result<Option<PathBuf>> {
    Ok(store.meta("sync_folder")?.map(PathBuf::from))
}

/// Stops syncing. Files in the shared folder stay for the other devices.
pub fn off(store: &Store) -> Result<()> {
    store.set_meta("sync_folder", None)?;
    store.forget_sync()
}

/// Writes through a temporary file, so that other devices never see half of one.
fn write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", crypto::hex(&crypto::random::<4>()?)));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Item IDs of the files in `dir`. Names that are not IDs are ignored.
fn ids(dir: &Path) -> Result<Vec<String>> {
    Ok(std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".pst")?.to_owned()))
        .filter(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect())
}

pub fn run(store: &mut Store) -> Result<Report> {
    let Some(root) = folder(store)? else { return Ok(Report::default()) };
    // A missing header means the drive is not mounted, not that everything was deleted.
    if !root.join("pst-sync.json").exists() {
        bail!("the sync folder is not available: {}", root.display());
    }
    let key = keychain::key(KEY)?.context("the sync key is missing from the keychain; run `pst sync setup` again")?;
    let (items, deleted) = (root.join("items"), root.join("deleted"));
    std::fs::create_dir_all(&items)?;
    std::fs::create_dir_all(&deleted)?;
    let file = |d: &Path, uid: &str| d.join(format!("{uid}.pst"));
    let mut report = Report::default();
    let wait = crate::config::Config::load()?.ocr;

    for uid in ids(&deleted)? {
        if store.sync_state(&uid)?.as_deref() != Some("gone") {
            store.delete_synced(&uid)?;
        }
    }
    for (uid, _) in store.sync_in_state("deleted")? {
        write(&file(&deleted, &uid), b"")?;
        remove(&file(&items, &uid))?;
        store.set_sync(&uid, None, "gone", false)?;
    }
    // Items that only passed this device's own limits stay on the other devices.
    for (uid, own) in store.sync_in_state("pruned")? {
        if own {
            remove(&file(&items, &uid))?;
        }
        store.set_sync(&uid, None, "gone", own)?;
    }
    for (uid, id) in store.unsynced(wait)? {
        let i = store.get(id)?;
        let reps = store.reps(id)?.into_iter().map(|(t, d)| (t, B64.encode(d))).collect();
        let p = serde_json::to_vec(&Payload { kind: i.kind, text: i.text, created: i.created, reps })?;
        write(&file(&items, &uid), &crypto::seal(&key, uid.as_bytes(), &p)?)?;
        store.set_sync(&uid, Some(id), "synced", true)?;
        report.sent += 1;
    }
    for uid in ids(&items)? {
        if store.sync_state(&uid)?.is_some() || file(&deleted, &uid).exists() {
            continue;
        }
        // One unreadable file, perhaps still downloading, must not stop the rest.
        match receive(&key, &uid, &file(&items, &uid)) {
            Ok((n, created)) => report.received += store.import(&uid, &n, created)? as usize,
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}

fn receive(key: &Key, uid: &str, path: &Path) -> Result<(NewItem, i64)> {
    if std::fs::metadata(path)?.len() > MAX_FILE {
        bail!("the file is too large");
    }
    let p: Payload = serde_json::from_slice(&crypto::open(key, uid.as_bytes(), &std::fs::read(path)?)?)?;
    let reps = p.reps.into_iter().map(|(t, d)| Ok((t, B64.decode(d)?))).collect::<Result<_>>()?;
    let n = NewItem { kind: p.kind, text: p.text, reps, app_id: None, app_name: Some("Another device".into()), sensitive: false };
    Ok((n, p.created.min(crate::store::now())))
}
