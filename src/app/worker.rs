//! Slow work off the main thread: storing, text recognition, hooks, AI and sync.
use crate::{
    ai,
    config::{Config, SecretPolicy},
    detect,
    mac::ocr,
    store::{Kind, Limits, NewItem, PNG, Store},
    sync, transform,
};
use anyhow::Result;
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

pub enum Job {
    Copied(NewItem, Config),
    Config(Config),
}

pub enum Event {
    /// Something for the bottom line of the settings window.
    Settings(String),
    /// The models Ollama has, or why it could not be asked.
    Models(std::result::Result<Vec<String>, String>),
    /// The history changed.
    Changed,
    /// An action produced this new item.
    Made(i64),
    Status(String),
}

/// Runs until the app quits.
pub fn history(mut store: Store, mut config: Config, jobs: Receiver<Job>, events: Sender<Event>) {
    let mut next_prune = Instant::now();
    loop {
        match jobs.recv_timeout(Duration::from_secs(20)) {
            Ok(Job::Copied(item, c)) => {
                if let Err(e) = copied(&mut store, item, &c, &events) {
                    let _ = events.send(Event::Status(format!("Not saved: {e:#}")));
                }
                next_prune = Instant::now();
            }
            Ok(Job::Config(c)) => {
                config = c;
                next_prune = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if Instant::now() >= next_prune {
            next_prune = Instant::now() + Duration::from_secs(20);
            let limits = Limits {
                max_items: config.max_items,
                max_age_days: config.max_age_days,
                secret_expiry_minutes: config.secret_expiry_minutes,
            };
            match store.prune(&limits) {
                Ok(0) => {}
                Ok(_) => drop(events.send(Event::Changed)),
                Err(e) => drop(events.send(Event::Status(format!("Cannot clean up: {e:#}")))),
            }
        }
    }
}

fn copied(store: &mut Store, mut item: NewItem, c: &Config, events: &Sender<Event>) -> Result<()> {
    if !item.sensitive && !matches!(item.kind, Kind::Image | Kind::File) {
        for h in &c.hooks {
            let app_ok = h.app.is_empty() || item.app_id.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&h.app));
            if !app_ok || !regex::Regex::new(&h.matches).is_ok_and(|r| r.is_match(&item.text)) {
                continue;
            }
            match transform::run_shell(&h.run, &item.text) {
                Ok(out) if h.replace && !out.trim().is_empty() => {
                    let new = NewItem::text(out.trim_end_matches('\n'));
                    // The original formatting no longer matches the new text.
                    (item.kind, item.text, item.reps) = (new.kind, new.text, vec![]);
                }
                Ok(_) => {}
                Err(e) => drop(events.send(Event::Status(format!("Hook: {e:#}")))),
            }
        }
    }
    store.add(&item)?;
    let _ = events.send(Event::Changed);
    Ok(())
}

/// Finds text in images. It has a thread of its own, because the first use after
/// an update of macOS can take a minute, and copies must not wait for it.
pub fn recognize_loop(mut store: Store, events: Sender<Event>) {
    loop {
        // An unreadable config keeps images waiting rather than skipping the check for secrets.
        if let Ok(c) = Config::load()
            && c.ocr
                && let Err(e) = recognize_new(&mut store, &c, &events) {
                    let _ = events.send(Event::Status(format!("{e:#}")));
                }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn recognize_new(store: &mut Store, c: &Config, events: &Sender<Event>) -> Result<()> {
    for id in store.unread_images()? {
        // The item can be deleted at any time while this runs.
        let Some((_, png)) = store.reps(id)?.into_iter().find(|r| r.0 == PNG) else { continue };
        let found = ocr::recognize(&png);
        let text = found.as_deref().unwrap_or_default();
        if c.secrets != SecretPolicy::Off && detect::is_secret(text) {
            if c.secrets == SecretPolicy::Skip {
                let _ = store.delete(id);
                let _ = events.send(Event::Changed);
                continue;
            }
            store.set_sensitive(id)?;
        }
        store.set_ocr(id, text)?;
        let _ = events.send(Event::Changed);
        found?;
    }
    Ok(())
}

pub enum Action {
    Transform(String),
    Script(String),
    Ai(String),
}

/// Runs an action on its own thread and stores the result as a new item.
pub fn act(id: i64, action: Action, c: Config, events: Sender<Event>) {
    std::thread::spawn(move || {
        let work = || -> Result<i64> {
            let mut store = Store::open_default()?;
            let item = store.get(id)?;
            let text = crate::cli::content(&item);
            let out = match &action {
                Action::Transform(t) => transform::apply(t, text)?,
                Action::Script(s) => transform::run_script(s, text)?,
                Action::Ai(a) => ai::run(&c, a, &item)?,
            };
            let mut new = NewItem::text(out);
            new.app_name = Some("Pst".into());
            // Anything made from a secret is still a secret.
            new.sensitive = item.sensitive || (c.secrets != SecretPolicy::Off && detect::is_secret(&new.text));
            store.add(&new)
        };
        let _ = events.send(match work() {
            Ok(id) => Event::Made(id),
            Err(e) => Event::Status(format!("{e:#}")),
        });
    });
}

/// Syncs every 30 seconds while a sync folder is set.
pub fn sync_loop(mut store: Store, events: Sender<Event>) {
    let mut last_error = String::new();
    loop {
        match sync::run(&mut store) {
            Ok(r) => {
                last_error.clear();
                if r.received > 0 && events.send(Event::Changed).is_err() {
                    return;
                }
            }
            // Reported once, not every 30 seconds.
            Err(e) if format!("{e:#}") != last_error => {
                last_error = format!("{e:#}");
                if events.send(Event::Status(format!("Sync: {last_error}"))).is_err() {
                    return;
                }
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_secs(30));
    }
}
