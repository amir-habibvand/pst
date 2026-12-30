//! Encryption and sync against real files. One test, because it sets PST_DIR.
use pst::{store::*, sync};

fn texts(s: &Store) -> Vec<String> {
    let mut v: Vec<String> = s.items().unwrap().into_iter().map(|i| i.text).collect();
    v.sort();
    v
}

fn dir_contains(dir: &std::path::Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|e| {
        if e.path().is_dir() {
            return dir_contains(&e.path(), needle);
        }
        std::fs::read(e.path()).unwrap().windows(needle.len()).any(|w| w == needle)
    })
}

#[test]
fn encryption_and_sync() {
    let home = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("PST_DIR", home.path()) };
    let (da, db, shared) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut a = Store::open(&da.path().join("h.db")).unwrap();
    let mut b = Store::open(&db.path().join("h.db")).unwrap();

    // Encryption leaves no plain text behind and can be reversed.
    let marker = "plain-marker-7391";
    let mut rich = NewItem::text(marker);
    rich.reps.push((HTML.into(), format!("<b>{marker}</b>").into_bytes()));
    let id = a.add(&rich).unwrap();
    a.set_snippet("sig", marker).unwrap();
    assert!(dir_contains(da.path(), marker.as_bytes()));
    a.set_encrypted(true).unwrap();
    assert!(!dir_contains(da.path(), marker.as_bytes()));
    assert_eq!(a.get(id).unwrap().text, marker);
    assert_eq!(a.snippets().unwrap()[0].1, marker);
    assert_eq!(a.add(&rich).unwrap(), id, "duplicates are still recognized");
    assert_eq!(a.reps(id).unwrap(), rich.reps);

    // Items travel both ways, encrypted, and shared content is not duplicated.
    sync::setup(&a, shared.path(), "correct horse battery").unwrap();
    assert!(sync::setup(&b, shared.path(), "wrong horse battery").is_err());
    sync::setup(&b, shared.path(), "correct horse battery").unwrap();
    b.add(&NewItem::text("from b")).unwrap();
    b.add(&NewItem::text("both")).unwrap();
    a.add(&NewItem::text("both")).unwrap();
    let mut secret = NewItem::text("secret");
    secret.sensitive = true;
    a.add(&secret).unwrap();
    for _ in 0..2 {
        sync::run(&mut a).unwrap();
        sync::run(&mut b).unwrap();
    }
    assert_eq!(texts(&a), ["both", "from b", marker, "secret"]);
    assert_eq!(texts(&b), ["both", "from b", marker]);
    assert!(!dir_contains(shared.path(), marker.as_bytes()));
    assert_eq!(sync::run(&mut a).unwrap(), sync::Report::default());

    // A deletion follows, even for content that both devices copied themselves.
    let find = |s: &Store, t: &str| s.items().unwrap().iter().find(|i| i.text == t).unwrap().id;
    a.delete(find(&a, "both")).unwrap();
    // Local limits do not delete anything elsewhere.
    b.set_pinned(find(&b, "from b"), true).unwrap();
    b.prune(&Limits { max_items: 0, max_age_days: 0, secret_expiry_minutes: 10 }).unwrap();
    for _ in 0..2 {
        sync::run(&mut a).unwrap();
        sync::run(&mut b).unwrap();
    }
    assert_eq!(texts(&a), ["from b", marker, "secret"]);
    assert_eq!(texts(&b), ["from b"]);

    // A damaged file is reported and skipped.
    std::fs::write(shared.path().join("items").join(format!("{}.pst", "ab".repeat(16))), b"junk").unwrap();
    assert_eq!(sync::run(&mut a).unwrap().failed, 1);

    // An unmounted folder is an error, never a mass deletion.
    std::fs::remove_file(shared.path().join("pst-sync.json")).unwrap();
    assert!(sync::run(&mut a).is_err());
    assert_eq!(a.items().unwrap().len(), 3);

    a.set_encrypted(false).unwrap();
    assert_eq!(a.get(id).unwrap().text, marker);
}
