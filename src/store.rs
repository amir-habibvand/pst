//! SQLite storage for history, snippets and sync state.
use crate::crypto::{self, Key, keychain};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{path::Path, time::Duration};

pub const RTF: &str = "public.rtf";
pub const HTML: &str = "public.html";
pub const PNG: &str = "public.png";
const DB_KEY: &str = "database";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Link,
    Color,
    Image,
    File,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Link => "link",
            Kind::Color => "color",
            Kind::Image => "image",
            Kind::File => "file",
        }
    }
    fn parse(s: &str) -> Kind {
        match s {
            "link" => Kind::Link,
            "color" => Kind::Color,
            "image" => Kind::Image,
            "file" => Kind::File,
            _ => Kind::Text,
        }
    }
}

/// A copy that has not been stored yet.
#[derive(Debug, Clone)]
pub struct NewItem {
    pub kind: Kind,
    /// The text, a description of the image, or one file path per line.
    pub text: String,
    /// Other formats of the same content, as `(type identifier, bytes)`.
    pub reps: Vec<(String, Vec<u8>)>,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    pub sensitive: bool,
}

impl NewItem {
    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        let kind = if crate::detect::is_link(&text) {
            Kind::Link
        } else if crate::detect::color(&text).is_some() {
            Kind::Color
        } else {
            Kind::Text
        };
        Self { kind, text, reps: vec![], app_id: None, app_name: None, sensitive: false }
    }

    pub fn size(&self) -> usize {
        self.text.len() + self.reps.iter().map(|r| r.1.len()).sum::<usize>()
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Item {
    pub id: i64,
    pub kind: Kind,
    pub text: String,
    pub created: i64,
    pub used: i64,
    pub copies: i64,
    pub pinned: bool,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    pub collection: Option<String>,
    pub sensitive: bool,
    pub ocr: Option<String>,
}

impl Item {
    pub fn blank() -> Self {
        Item {
            id: 0,
            kind: Kind::Text,
            text: String::new(),
            created: 0,
            used: 0,
            copies: 1,
            pinned: false,
            app_id: None,
            app_name: None,
            collection: None,
            sensitive: false,
            ocr: None,
        }
    }
}

pub struct Limits {
    pub max_items: usize,
    pub max_age_days: u32,
    pub secret_expiry_minutes: u32,
}

pub struct Store {
    db: Connection,
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(name TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS items(
  id INTEGER PRIMARY KEY AUTOINCREMENT, uid TEXT NOT NULL UNIQUE, hash TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL, text BLOB NOT NULL, ocr BLOB, created INTEGER NOT NULL, used INTEGER NOT NULL,
  copies INTEGER NOT NULL DEFAULT 1, pinned INTEGER NOT NULL DEFAULT 0, app_id TEXT, app_name TEXT,
  collection TEXT, sensitive INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS items_used ON items(used);
CREATE TABLE IF NOT EXISTS reps(
  item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE, type TEXT NOT NULL, data BLOB NOT NULL,
  PRIMARY KEY(item_id, type));
CREATE TABLE IF NOT EXISTS snippets(name TEXT PRIMARY KEY, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS sync(uid TEXT PRIMARY KEY, item_id INTEGER, state TEXT NOT NULL, own INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS sync_item ON sync(item_id);
";

fn meta(db: &Connection, name: &str) -> Result<Option<String>> {
    Ok(db.query_row("SELECT value FROM meta WHERE name=?", [name], |r| r.get(0)).optional()?)
}

/// The key in force, read from the database each time because another process can change it.
fn cipher(db: &Connection) -> Result<Option<Key>> {
    if meta(db, "encrypted")?.is_none() {
        return Ok(None);
    }
    thread_local!(static CACHE: std::cell::Cell<Option<Key>> = const { std::cell::Cell::new(None) });
    if let Some(k) = CACHE.get().filter(|_| !cfg!(debug_assertions)) {
        return Ok(Some(k));
    }
    let k = keychain::key(DB_KEY)?.context("the history is encrypted, but its key is missing from the keychain")?;
    CACHE.set(Some(k));
    Ok(Some(k))
}

fn put(k: &Option<Key>, col: &str, data: &[u8]) -> Result<Vec<u8>> {
    match k {
        Some(k) => crypto::seal(k, col.as_bytes(), data),
        None => Ok(data.to_vec()),
    }
}

fn take(k: &Option<Key>, col: &str, data: Vec<u8>) -> Result<Vec<u8>> {
    match k {
        Some(k) => crypto::open(k, col.as_bytes(), &data),
        None => Ok(data),
    }
}

fn take_text(k: &Option<Key>, col: &str, data: Vec<u8>) -> Result<String> {
    Ok(String::from_utf8_lossy(&take(k, col, data)?).into_owned())
}

/// Identifies content. With encryption on it is keyed, so that it reveals nothing.
fn fingerprint(k: &Option<Key>, kind: Kind, text: &str, png: Option<&[u8]>) -> String {
    let mut h = match k {
        Some(k) => blake3::Hasher::new_keyed(k),
        None => blake3::Hasher::new(),
    };
    match (kind, png) {
        (Kind::Image, Some(p)) => h.update(b"image\0").update(p),
        (Kind::File, _) => h.update(b"file\0").update(text.as_bytes()),
        _ => h.update(b"text\0").update(text.as_bytes()),
    };
    h.finalize().to_hex().to_string()
}

impl Store {
    pub fn open_default() -> Result<Self> {
        Self::open(&crate::config::data_dir()?.join("history.db"))
    }

    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        crate::config::restrict(path, 0o600)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        // Deleted content is overwritten instead of left in free pages.
        db.pragma_update(None, "secure_delete", true)?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    fn write<T>(&mut self, f: impl FnOnce(&Transaction, &Option<Key>) -> Result<T>) -> Result<T> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let k = cipher(&tx)?;
        let out = f(&tx, &k)?;
        tx.commit()?;
        Ok(out)
    }

    fn read<T>(&self, f: impl FnOnce(&Connection, &Option<Key>) -> Result<T>) -> Result<T> {
        let tx = self.db.unchecked_transaction()?;
        let k = cipher(&tx)?;
        f(&tx, &k)
    }

    pub fn meta(&self, name: &str) -> Result<Option<String>> {
        meta(&self.db, name)
    }

    pub fn set_meta(&self, name: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => self.db.execute("INSERT OR REPLACE INTO meta VALUES(?,?)", [name, v])?,
            None => self.db.execute("DELETE FROM meta WHERE name=?", [name])?,
        };
        Ok(())
    }

    /// Changes whenever any other connection writes.
    pub fn version(&self) -> i64 {
        self.db.query_row("PRAGMA data_version", [], |r| r.get(0)).unwrap_or(0)
    }

    /// Stores a copy, or moves it to the top if the same content is already there.
    pub fn add(&mut self, n: &NewItem) -> Result<i64> {
        let uid = crypto::hex(&crypto::random::<16>()?);
        self.write(|tx, k| insert(tx, k, n, &uid, now()).map(|r| r.0))
    }

    pub fn items(&self) -> Result<Vec<Item>> {
        self.read(|db, k| {
            let mut q = db.prepare(&format!("{SELECT} ORDER BY used DESC, id DESC"))?;
            let mut rows = q.query([])?;
            let mut out = vec![];
            while let Some(r) = rows.next()? {
                out.push(item(r, k)?);
            }
            Ok(out)
        })
    }

    pub fn get(&self, id: i64) -> Result<Item> {
        self.read(|db, k| {
            let mut q = db.prepare(&format!("{SELECT} WHERE id=?"))?;
            let mut rows = q.query([id])?;
            match rows.next()? {
                Some(r) => item(r, k),
                None => bail!("no item with id {id}"),
            }
        })
    }

    pub fn reps(&self, id: i64) -> Result<Vec<(String, Vec<u8>)>> {
        self.read(|db, k| reps(db, k, id))
    }

    pub fn touch(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE items SET used=? WHERE id=?", params![now(), id])?;
        Ok(())
    }

    pub fn set_pinned(&self, id: i64, on: bool) -> Result<()> {
        self.changed(id, self.db.execute("UPDATE items SET pinned=? WHERE id=?", params![on, id])?)
    }

    pub fn set_collection(&self, id: i64, name: Option<&str>) -> Result<()> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        self.changed(id, self.db.execute("UPDATE items SET collection=? WHERE id=?", params![name, id])?)
    }

    fn changed(&self, id: i64, rows: usize) -> Result<()> {
        if rows == 0 { bail!("no item with id {id}") } else { Ok(()) }
    }

    pub fn set_ocr(&mut self, id: i64, text: &str) -> Result<()> {
        self.write(|tx, k| {
            tx.execute("UPDATE items SET ocr=? WHERE id=?", params![put(k, "ocr", text.as_bytes())?, id])?;
            Ok(())
        })
    }

    /// Images that text recognition has not seen yet, newest first.
    pub fn unread_images(&self) -> Result<Vec<i64>> {
        let mut q = self.db.prepare("SELECT id FROM items WHERE kind='image' AND ocr IS NULL ORDER BY id DESC")?;
        let v = q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    pub fn set_sensitive(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE items SET sensitive=1 WHERE id=?", [id])?;
        Ok(())
    }

    pub fn collections(&self) -> Result<Vec<(String, i64)>> {
        let mut q = self.db.prepare("SELECT collection, count(*) FROM items WHERE collection IS NOT NULL GROUP BY 1 ORDER BY 1")?;
        let v = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    pub fn delete(&mut self, id: i64) -> Result<()> {
        let n = self.write(|tx, _| remove(tx, "id=?1", params![id], "deleted"))?;
        self.changed(id, n)
    }

    /// Deletes the history. Pinned items and collections stay unless `all` is set.
    pub fn clear(&mut self, all: bool) -> Result<usize> {
        let keep = if all { "1" } else { "pinned=0 AND collection IS NULL" };
        let n = self.write(|tx, _| remove(tx, keep, params![], "deleted"))?;
        self.checkpoint()?;
        Ok(n)
    }

    /// Applies the retention limits.
    pub fn prune(&mut self, l: &Limits) -> Result<usize> {
        let now = now();
        self.write(|tx, _| {
            const FREE: &str = "pinned=0 AND collection IS NULL";
            let mut n = remove(tx, &format!("{FREE} AND sensitive=1 AND created < ?1"), params![now - l.secret_expiry_minutes as i64 * 60_000], "pruned")?;
            if l.max_age_days > 0 {
                n += remove(tx, &format!("{FREE} AND used < ?1"), params![now - l.max_age_days as i64 * 86_400_000], "pruned")?;
            }
            n += remove(
                tx,
                &format!("id IN (SELECT id FROM items WHERE {FREE} ORDER BY used DESC, id DESC LIMIT -1 OFFSET ?1)"),
                params![l.max_items as i64],
                "pruned",
            )?;
            Ok(n)
        })
    }

    fn checkpoint(&self) -> Result<()> {
        // Another open connection can hold this back; the log is then cleared later.
        let _ = self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(())
    }

    pub fn snippets(&self) -> Result<Vec<(String, String)>> {
        self.read(|db, k| {
            let mut q = db.prepare("SELECT name, body FROM snippets ORDER BY name COLLATE NOCASE")?;
            let rows: Vec<(String, Vec<u8>)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            rows.into_iter().map(|(n, b)| Ok((n, take_text(k, "snippet", b)?))).collect()
        })
    }

    pub fn set_snippet(&mut self, name: &str, body: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a snippet needs a name");
        }
        self.write(|tx, k| {
            tx.execute("INSERT OR REPLACE INTO snippets VALUES(?,?)", params![name, put(k, "snippet", body.as_bytes())?])?;
            Ok(())
        })
    }

    pub fn delete_snippet(&self, name: &str) -> Result<()> {
        if self.db.execute("DELETE FROM snippets WHERE name=?", [name])? == 0 {
            bail!("no snippet named {name:?}");
        }
        Ok(())
    }

    pub fn encrypted(&self) -> Result<bool> {
        Ok(self.meta("encrypted")?.is_some())
    }

    /// Turns encryption on or off and rewrites all content.
    pub fn set_encrypted(&mut self, on: bool) -> Result<()> {
        if self.encrypted()? == on {
            return Ok(());
        }
        let new = if on {
            // An existing key is reused, so that a backup of the database stays readable.
            Some(match keychain::key(DB_KEY)? {
                Some(k) => k,
                None => {
                    let k = crypto::random::<32>()?;
                    keychain::set(DB_KEY, &k)?;
                    if keychain::key(DB_KEY)? != Some(k) {
                        bail!("the keychain did not keep the new key");
                    }
                    k
                }
            })
        } else {
            None
        };
        self.write(|tx, old| {
            let ids: Vec<i64> = tx.prepare("SELECT id FROM items")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            for id in ids {
                let (kind, text, ocr): (String, Vec<u8>, Option<Vec<u8>>) =
                    tx.query_row("SELECT kind, text, ocr FROM items WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                let text = take(old, "text", text)?;
                let ocr = ocr.map(|o| put(&new, "ocr", &take(old, "ocr", o)?)).transpose()?;
                let reps = reps(tx, old, id)?;
                let png = reps.iter().find(|r| r.0 == PNG).map(|r| r.1.as_slice());
                let hash = fingerprint(&new, Kind::parse(&kind), &String::from_utf8_lossy(&text), png);
                tx.execute("UPDATE items SET text=?, ocr=?, hash=? WHERE id=?", params![put(&new, "text", &text)?, ocr, hash, id])?;
                for (t, d) in &reps {
                    tx.execute("UPDATE reps SET data=? WHERE item_id=? AND type=?", params![put(&new, t, d)?, id, t])?;
                }
            }
            let snippets: Vec<(String, Vec<u8>)> =
                tx.prepare("SELECT name, body FROM snippets")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            for (n, b) in snippets {
                tx.execute("UPDATE snippets SET body=? WHERE name=?", params![put(&new, "snippet", &take(old, "snippet", b)?)?, n])?;
            }
            if on {
                tx.execute("INSERT INTO meta VALUES('encrypted','1')", [])?;
            } else {
                tx.execute("DELETE FROM meta WHERE name='encrypted'", [])?;
            }
            Ok(())
        })?;
        self.db.execute_batch("VACUUM")?;
        self.checkpoint()
    }

    // ---- sync bookkeeping, used by sync.rs ----

    /// Items that no sync folder has seen yet. With `wait`, images stay out until
    /// text recognition has checked them for secrets.
    pub(crate) fn unsynced(&self, wait: bool) -> Result<Vec<(String, i64)>> {
        let mut q = self.db.prepare(
            "SELECT uid, id FROM items WHERE sensitive=0 AND kind<>'file' AND NOT (?1 AND kind='image' AND ocr IS NULL)
             AND uid NOT IN (SELECT uid FROM sync)",
        )?;
        let v = q.query_map([wait], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    pub(crate) fn sync_state(&self, uid: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT state FROM sync WHERE uid=?", [uid], |r| r.get(0)).optional()?)
    }

    pub(crate) fn set_sync(&self, uid: &str, item: Option<i64>, state: &str, own: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO sync VALUES(?1,?2,?3,?4) ON CONFLICT(uid) DO UPDATE SET item_id=?2, state=?3",
            params![uid, item, state, own],
        )?;
        Ok(())
    }

    pub(crate) fn sync_in_state(&self, state: &str) -> Result<Vec<(String, bool)>> {
        let mut q = self.db.prepare("SELECT uid, own FROM sync WHERE state=?")?;
        let v = q.query_map([state], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    pub(crate) fn forget_sync(&self) -> Result<()> {
        self.db.execute("DELETE FROM sync", [])?;
        Ok(())
    }

    /// Adds an item from another device. Content that is already here is only linked.
    pub(crate) fn import(&mut self, uid: &str, n: &NewItem, created: i64) -> Result<bool> {
        self.write(|tx, k| {
            let (id, new) = insert_or_find(tx, k, n, uid, created)?;
            tx.execute("INSERT OR REPLACE INTO sync VALUES(?,?,'synced',0)", params![uid, id])?;
            Ok(new)
        })
    }

    /// Deletes the item that another device deleted.
    pub(crate) fn delete_synced(&mut self, uid: &str) -> Result<()> {
        self.write(|tx, _| {
            let id: Option<i64> = tx.query_row("SELECT item_id FROM sync WHERE uid=? AND state='synced'", [uid], |r| r.get(0)).optional()?.flatten();
            if let Some(id) = id {
                remove(tx, "id=?1", params![id], "deleted")?;
            }
            tx.execute("INSERT OR REPLACE INTO sync VALUES(?,NULL,'gone',0)", [uid])?;
            Ok(())
        })
    }
}

const SELECT: &str = "SELECT id, kind, text, created, used, copies, pinned, app_id, app_name, collection, sensitive, ocr FROM items";

fn item(r: &rusqlite::Row, k: &Option<Key>) -> Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        kind: Kind::parse(&r.get::<_, String>(1)?),
        text: take_text(k, "text", r.get(2)?)?,
        created: r.get(3)?,
        used: r.get(4)?,
        copies: r.get(5)?,
        pinned: r.get(6)?,
        app_id: r.get(7)?,
        app_name: r.get(8)?,
        collection: r.get(9)?,
        sensitive: r.get(10)?,
        ocr: r.get::<_, Option<Vec<u8>>>(11)?.map(|o| take_text(k, "ocr", o)).transpose()?,
    })
}

fn reps(db: &Connection, k: &Option<Key>, id: i64) -> Result<Vec<(String, Vec<u8>)>> {
    let mut q = db.prepare("SELECT type, data FROM reps WHERE item_id=?")?;
    let rows: Vec<(String, Vec<u8>)> = q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    rows.into_iter().map(|(t, d)| { let d = take(k, &t, d)?; Ok((t, d)) }).collect()
}

fn insert(tx: &Transaction, k: &Option<Key>, n: &NewItem, uid: &str, time: i64) -> Result<(i64, bool)> {
    let (id, new) = insert_or_find(tx, k, n, uid, time)?;
    if !new {
        // The newest copy decides the formats, so stale formatting never lingers.
        tx.execute(
            "UPDATE items SET used=?1, copies=copies+1, app_id=coalesce(?2,app_id), app_name=coalesce(?3,app_name),
             created=CASE WHEN sensitive OR ?5 THEN ?1 ELSE created END, sensitive=(sensitive OR ?5) WHERE id=?4",
            params![time, n.app_id, n.app_name, id, n.sensitive],
        )?;
        tx.execute("DELETE FROM reps WHERE item_id=?", [id])?;
        write_reps(tx, k, id, n)?;
    }
    Ok((id, new))
}

fn insert_or_find(tx: &Transaction, k: &Option<Key>, n: &NewItem, uid: &str, time: i64) -> Result<(i64, bool)> {
    let png = n.reps.iter().find(|r| r.0 == PNG).map(|r| r.1.as_slice());
    let hash = fingerprint(k, n.kind, &n.text, png);
    if let Some(id) = tx.query_row("SELECT id FROM items WHERE hash=?", [&hash], |r| r.get(0)).optional()? {
        return Ok((id, false));
    }
    tx.execute(
        "INSERT INTO items(uid,hash,kind,text,created,used,app_id,app_name,sensitive) VALUES(?,?,?,?,?,?,?,?,?)",
        params![uid, hash, n.kind.name(), put(k, "text", n.text.as_bytes())?, time, time, n.app_id, n.app_name, n.sensitive],
    )?;
    let id = tx.last_insert_rowid();
    write_reps(tx, k, id, n)?;
    Ok((id, true))
}

fn write_reps(tx: &Transaction, k: &Option<Key>, id: i64, n: &NewItem) -> Result<()> {
    for (t, d) in &n.reps {
        tx.execute("INSERT OR REPLACE INTO reps VALUES(?,?,?)", params![id, t, put(k, t, d)?])?;
    }
    Ok(())
}

/// Deletes matching items and records how, so that sync can follow.
fn remove(tx: &Transaction, filter: &str, p: &[&dyn rusqlite::ToSql], state: &str) -> Result<usize> {
    tx.execute(
        &format!("UPDATE sync SET state='{state}', item_id=NULL WHERE state='synced' AND item_id IN (SELECT id FROM items WHERE {filter})"),
        p,
    )?;
    Ok(tx.execute(&format!("DELETE FROM items WHERE {filter}"), p)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("t.db")).unwrap();
        (d, s)
    }
    const L: Limits = Limits { max_items: 2, max_age_days: 1, secret_expiry_minutes: 10 };

    #[test]
    fn duplicates_move_to_the_top() {
        let (_d, mut s) = store();
        let a = s.add(&NewItem::text("a")).unwrap();
        s.add(&NewItem::text("b")).unwrap();
        s.db.execute("UPDATE items SET used=used-1000", []).unwrap();
        assert_eq!(s.add(&NewItem::text("a")).unwrap(), a);
        let i = s.items().unwrap();
        assert_eq!((i.len(), i[0].id, i[0].copies), (2, a, 2));
    }

    #[test]
    fn a_plain_recopy_drops_old_formatting() {
        let (_d, mut s) = store();
        let mut rich = NewItem::text("a");
        rich.reps.push((RTF.into(), b"{\\rtf1}".to_vec()));
        let id = s.add(&rich).unwrap();
        assert_eq!(s.reps(id).unwrap().len(), 1);
        s.add(&NewItem::text("a")).unwrap();
        assert!(s.reps(id).unwrap().is_empty());
    }

    #[test]
    fn pruning_keeps_pins_and_collections() {
        let (_d, mut s) = store();
        let ids: Vec<i64> = (0..6).map(|n| s.add(&NewItem::text(format!("t{n}"))).unwrap()).collect();
        s.set_pinned(ids[0], true).unwrap();
        s.set_collection(ids[1], Some("work")).unwrap();
        assert_eq!(s.prune(&L).unwrap(), 2);
        s.db.execute("UPDATE items SET used=0", []).unwrap();
        assert_eq!(s.prune(&L).unwrap(), 2);
        assert_eq!(s.items().unwrap().len(), 2);
        assert_eq!(s.clear(false).unwrap(), 0);
        assert_eq!(s.clear(true).unwrap(), 2);
    }

    #[test]
    fn secrets_expire() {
        let (_d, mut s) = store();
        let mut n = NewItem::text("x");
        n.sensitive = true;
        s.add(&n).unwrap();
        assert_eq!(s.prune(&L).unwrap(), 0);
        s.db.execute("UPDATE items SET created=created-?", [11 * 60_000]).unwrap();
        assert_eq!(s.prune(&L).unwrap(), 1);

        // Like pins, collections are never cleaned up.
        for in_collection in [true, false] {
            let id = s.add(&n).unwrap();
            if in_collection { s.set_collection(id, Some("work")).unwrap() } else { s.set_pinned(id, true).unwrap() }
            s.db.execute("UPDATE items SET created=0, used=0", []).unwrap();
            assert_eq!(s.prune(&L).unwrap(), 0);
            s.delete(id).unwrap();
        }
    }

    #[test]
    fn a_recopy_can_turn_out_to_be_a_secret() {
        let (_d, mut s) = store();
        // Saved while the check for secrets was off.
        let mut n = NewItem::text("x");
        let id = s.add(&n).unwrap();
        s.db.execute("UPDATE items SET created=0", []).unwrap();
        n.sensitive = true;
        assert_eq!(s.add(&n).unwrap(), id);
        assert!(s.get(id).unwrap().sensitive);
        // The time until it is deleted starts now.
        assert_eq!(s.prune(&L).unwrap(), 0);
        n.sensitive = false;
        s.add(&n).unwrap();
        assert!(s.get(id).unwrap().sensitive);
    }

    #[test]
    fn images_wait_for_the_secret_check_before_sync() {
        let (_d, mut s) = store();
        let mut n = NewItem::text("Image 1×1");
        n.kind = Kind::Image;
        n.reps.push((PNG.into(), vec![1]));
        let id = s.add(&n).unwrap();
        assert_eq!(s.unread_images().unwrap(), [id]);
        assert!(s.unsynced(true).unwrap().is_empty());
        assert_eq!(s.unsynced(false).unwrap().len(), 1);
        s.set_ocr(id, "").unwrap();
        assert_eq!(s.unsynced(true).unwrap().len(), 1);
        assert!(s.unread_images().unwrap().is_empty());
    }

    #[test]
    fn missing_items_are_errors() {
        let (_d, mut s) = store();
        assert!(s.get(9).is_err() && s.delete(9).is_err() && s.set_pinned(9, true).is_err());
    }
}
