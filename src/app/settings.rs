//! The settings window. Every control edits the settings file or the store
//! right away, so the window, the file and the `pst` command always agree.
use super::{ui, with_app, worker::Event};
use crate::{
    ai,
    config::{self, AiAction, Config, Hook},
    mac::login,
    search, skill,
    store::{Item, Store},
    sync,
};
use anyhow::{Context, Result, bail};
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{OnceCell, RefCell},
    ptr::NonNull,
};

const W: f64 = 640.0;
const H: f64 = 560.0;
const SECRETS: [(&str, &str); 3] =
    [("mask", "Hide them and delete them soon"), ("skip", "Never record them"), ("off", "Treat them like other text")];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Apps,
    Patterns,
    Snippets,
    Actions,
    Hooks,
}

impl Kind {
    const ALL: [(&str, Kind); 5] =
        [("apps", Kind::Apps), ("patterns", Kind::Patterns), ("snippets", Kind::Snippets), ("actions", Kind::Actions), ("hooks", Kind::Hooks)];

    fn name(self) -> &'static str {
        Self::ALL.iter().find(|k| k.1 == self).unwrap().0
    }
}

struct List {
    kind: Kind,
    table: Retained<NSTableView>,
    rows: Vec<String>,
}

pub struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    tabs: OnceCell<Retained<NSTabView>>,
    status: OnceCell<Retained<NSTextField>>,
    controls: RefCell<Vec<(String, Retained<NSControl>)>>,
    lists: RefCell<Vec<List>>,
    /// The hotkey setting that is waiting for a key press, and its event monitor.
    recording: RefCell<Option<(String, Retained<AnyObject>)>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Settings does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PstSettings"]
    #[ivars = Ivars]
    pub struct Settings;

    unsafe impl NSObjectProtocol for Settings {}

    unsafe impl NSControlTextEditingDelegate for Settings {}

    unsafe impl NSWindowDelegate for Settings {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, w: &NSWindow) -> bool {
            // Ends editing, which saves the field that is being typed in.
            w.makeFirstResponder(None);
            self.stop_recording();
            true
        }
    }

    unsafe impl NSTableViewDataSource for Settings {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn row_count(&self, t: &NSTableView) -> isize {
            self.ivars().lists.borrow().iter().find(|l| std::ptr::eq(&*l.table, t)).map_or(0, |l| l.rows.len() as isize)
        }
    }

    unsafe impl NSTableViewDelegate for Settings {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn row_view(&self, t: &NSTableView, _c: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            self.row(t, row as usize)
        }
    }

    impl Settings {
        #[unsafe(method(changed:))]
        fn changed_(&self, sender: &NSControl) {
            let Some(key) = sender.identifier() else { return };
            let done = self.change(&key.to_string(), sender);
            self.finish(done);
        }

        #[unsafe(method(pressed:))]
        fn pressed_(&self, sender: &NSControl) {
            let Some(command) = sender.identifier() else { return };
            let done = self.press(&command.to_string());
            self.finish(done);
        }
    }
);

/// What a list row holds, read again whenever it is needed.
struct Data {
    config: Config,
    snippets: Vec<(String, String)>,
}

impl Settings {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            window: OnceCell::new(),
            tabs: OnceCell::new(),
            status: OnceCell::new(),
            controls: RefCell::default(),
            lists: RefCell::default(),
            recording: RefCell::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    pub fn visible(&self) -> bool {
        self.ivars().window.get().is_some_and(|w| w.isVisible())
    }

    pub fn window(&self) -> &NSWindow {
        self.ivars().window.get_or_init(|| self.build())
    }

    pub fn show(&self) {
        let w = self.window();
        if !w.isVisible() {
            w.center();
            self.note("");
        }
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        w.makeKeyAndOrderFront(None);
        self.refresh();
        self.find_models();
    }

    #[cfg(debug_assertions)]
    pub fn select_tab(&self, n: isize) {
        self.window();
        self.ivars().tabs.get().unwrap().selectTabViewItemAtIndex(n);
        self.refresh();
    }

    /// Uses controls like a person would: `ocr` clicks and `max_items=5` types.
    /// `hotkey=8` presses the recorder and then Control with key code 8.
    #[cfg(debug_assertions)]
    pub fn simulate(&self, steps: &str) {
        for step in steps.split_whitespace() {
            let (key, value) = step.split_once('=').unwrap_or((step, ""));
            let control = self.ivars().controls.borrow().iter().find(|c| c.0 == key).expect("a control").1.clone();
            if let Some(b) = control.downcast_ref::<NSButton>() {
                unsafe { b.performClick(None) };
                if let Ok(code) = value.parse() {
                    let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::Control, 0.0, 0, None, ns_string!(""), ns_string!(""), false, code,
                    );
                    self.recorded(&e.unwrap());
                }
            } else {
                control.setStringValue(&NSString::from_str(value));
                unsafe { control.sendAction_to(control.action(), control.target().as_deref()) };
            }
            eprintln!("{step}: {}", self.ivars().status.get().unwrap().stringValue());
        }
    }

    pub fn note(&self, text: &str) {
        if let Some(s) = self.ivars().status.get() {
            s.setStringValue(&NSString::from_str(text));
            s.setToolTip(Some(&NSString::from_str(text)));
        }
    }

    fn finish(&self, done: Result<&str>) {
        match done {
            Ok(m) => self.note(m),
            Err(e) => self.note(&format!("Not changed: {e:#}")),
        }
        self.refresh();
    }

    /// Runs slow work on another thread; its result appears at the bottom of the window.
    fn background(&self, work: impl FnOnce() -> Result<String> + Send + 'static) {
        let Some(events) = with_app(|a| a.ivars().sender.clone()) else { return };
        std::thread::spawn(move || {
            let _ = events.send(Event::Settings(work().unwrap_or_else(|e| format!("Not done: {e:#}"))));
        });
    }

    pub fn find_models(&self) {
        let Some(events) = with_app(|a| a.ivars().sender.clone()) else { return };
        let Ok(c) = Config::load() else { return };
        std::thread::spawn(move || {
            let _ = events.send(Event::Models(ai::models(&c.ai.url).map_err(|e| format!("{e:#}"))));
        });
    }

    pub fn show_models(&self, found: &std::result::Result<Vec<String>, String>) {
        let model = Config::load().map(|c| c.ai.model).unwrap_or_default();
        self.set("ai-state", &match found {
            Ok(m) if m.is_empty() => "Ollama is running, but no model is downloaded yet.".into(),
            Ok(m) if model.is_empty() || m.contains(&model) || m.contains(&format!("{model}:latest")) => "Ollama is running and the model is ready.".into(),
            Ok(_) => format!("{model} is not downloaded yet. Press Download, or choose another model."),
            Err(e) => e.clone(),
        });
        let controls = self.ivars().controls.borrow();
        let combo = controls.iter().find(|c| c.0 == "ai.model").and_then(|c| c.1.downcast_ref::<NSComboBox>());
        if let (Some(b), Ok(models)) = (combo, found) {
            b.removeAllItems();
            for m in models {
                unsafe { b.addItemWithObjectValue(&NSString::from_str(m)) };
            }
        }
    }

    fn row(&self, t: &NSTableView, n: usize) -> Option<Retained<NSView>> {
        let lists = self.ivars().lists.borrow();
        let text = lists.iter().find(|l| std::ptr::eq(&*l.table, t))?.rows.get(n)?;
        let l = NSTextField::labelWithString(&NSString::from_str(text), self.mtm());
        l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        Some(l.into_super().into_super())
    }

    // ---- values ----

    fn set(&self, key: &str, text: &str) {
        if let Some((_, c)) = self.ivars().controls.borrow().iter().find(|c| c.0 == key) {
            c.setStringValue(&NSString::from_str(text));
        }
    }

    fn data(&self) -> Result<Data> {
        Ok(Data { config: Config::load()?, snippets: Store::open_default()?.snippets()? })
    }

    /// Shows the current values, except in a field that is being edited.
    pub fn refresh(&self) {
        let s = self.ivars();
        let data = match self.data() {
            Ok(d) => d,
            Err(e) => return self.note(&format!("{e:#}")),
        };
        let store = Store::open_default();
        for (key, c) in s.controls.borrow().iter() {
            let state = |on: bool| {
                if let Some(b) = c.downcast_ref::<NSButton>() {
                    b.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
                }
            };
            match key.as_str() {
                "login" => state(login::enabled()),
                "skill" => c.setStringValue(&NSString::from_str(if skill::installed() { "The skill is installed." } else { "The skill is not installed." })),
                "encrypt" => state(store.as_ref().is_ok_and(|s| s.encrypted().unwrap_or(false))),
                "sync-state" => {
                    let folder = store.as_ref().ok().and_then(|s| sync::folder(s).ok().flatten());
                    let text = folder.map_or("Sync is off.".into(), |f| format!("Syncing through {}", f.display()));
                    c.setStringValue(&NSString::from_str(&text));
                }
                "hotkey" | "sequence_hotkey" => {
                    let Some(b) = c.downcast_ref::<NSButton>() else { continue };
                    let waiting = s.recording.borrow().as_ref().is_some_and(|r| r.0 == *key);
                    let text = if waiting { "Press keys, or Esc".into() } else { pretty(&current(&data.config, key)) };
                    b.setTitle(&NSString::from_str(&text));
                }
                _ => {
                    let Ok(v) = config::get(&data.config, key) else { continue };
                    if let Some(p) = c.downcast_ref::<NSPopUpButton>() {
                        let at = SECRETS.iter().position(|o| Some(o.0) == v.as_str()).unwrap_or(0);
                        p.selectItemAtIndex(at as isize);
                    } else if let Some(on) = v.as_bool() {
                        state(on);
                    } else if c.currentEditor().is_none() {
                        c.setStringValue(&NSString::from_str(&current(&data.config, key)));
                    }
                }
            }
        }
        let mut tables = vec![];
        for l in s.lists.borrow_mut().iter_mut() {
            let rows = rows(l.kind, &data);
            if rows != l.rows {
                l.rows = rows;
                tables.push(l.table.clone());
            }
        }
        // The table asks for its rows again, so the list must not be borrowed here.
        tables.iter().for_each(|t| t.reloadData());
    }

    fn change(&self, key: &str, sender: &NSControl) -> Result<&'static str> {
        let on = sender.downcast_ref::<NSButton>().map(|b| b.state() == NSControlStateValueOn);
        let value = if let Some(p) = sender.downcast_ref::<NSPopUpButton>() {
            SECRETS.get(p.indexOfSelectedItem() as usize).context("nothing is selected")?.0.to_owned()
        } else if let Some(on) = on {
            on.to_string()
        } else {
            sender.stringValue().to_string().trim().to_owned()
        };
        match key {
            "login" => login::set(on == Some(true))?,
            "encrypt" => {
                let on = on == Some(true);
                self.background(move || {
                    Store::open_default()?.set_encrypted(on)?;
                    Ok(if on { "The history is encrypted." } else { "The history is no longer encrypted." }.into())
                });
                return Ok("Working…");
            }
            // Leaving a field also ends up here, without a change.
            _ if current(&Config::load()?, key) == value => return Ok(""),
            _ => config::set(key, &[value])?,
        }
        if key.starts_with("ai.") {
            self.find_models();
        }
        Ok("Saved.")
    }

    // ---- buttons ----

    fn press(&self, command: &str) -> Result<&'static str> {
        let mtm = self.mtm();
        let (name, arg) = command.split_once(':').unwrap_or((command, ""));
        if let Some((_, kind)) = Kind::ALL.iter().find(|k| k.0 == arg) {
            return self.edit_list(name, *kind);
        }
        match name {
            "record" => {
                self.record(arg);
                return Ok("");
            }
            "command" => {
                with_app(|a| a.try_command(arg)).transpose()?;
            }
            "reset" => {
                let detail = "Hotkeys, limits, ignored apps, hooks and AI actions go back to the defaults. The history and snippets stay. Your current file is saved as config.toml.old.";
                if form(mtm, "Restore the default settings?", detail, "Restore", &[]).is_some() {
                    config::reset()?;
                    return Ok("The default settings are back.");
                }
            }
            "clear-all" => {
                if form(mtm, "Delete everything?", "This also deletes pinned items and collections. Snippets stay.", "Delete Everything", &[]).is_some() {
                    Store::open_default()?.clear(true)?;
                    return Ok("The history is empty.");
                }
            }
            "skill-install" => return skill::install(None, false).map(|_| "Installed. It is updated together with Pst."),
            "skill-remove" => return skill::remove(None).map(|_| "Removed."),
            "models" => {
                self.set("ai-state", "Looking for Ollama…");
                self.find_models();
            }
            "download" => {
                let c = Config::load()?.ai;
                let detail = format!("Ollama downloads {} from ollama.com. This can take a while and several gigabytes of space.", c.model);
                if form(mtm, "Download the model?", &detail, "Download", &[]).is_some() {
                    self.background(move || {
                        ai::download(&c.url, &c.model)?;
                        Ok(format!("{} is ready.", c.model))
                    });
                    return Ok("Downloading… You can close this window.");
                }
            }
            "sync-setup" => return self.set_up_sync(),
            "sync-now" => {
                if sync::folder(&Store::open_default()?)?.is_none() {
                    bail!("choose a sync folder first");
                }
                self.background(|| {
                    let r = sync::run(&mut Store::open_default()?)?;
                    Ok(format!("Sent {}, received {}, unreadable {}.", r.sent, r.received, r.failed))
                });
                return Ok("Syncing…");
            }
            "sync-off" => {
                sync::off(&Store::open_default()?)?;
                return Ok("Sync is off. Files in the folder stay for your other Macs.");
            }
            _ => {}
        }
        Ok("")
    }

    fn set_up_sync(&self) -> Result<&'static str> {
        let p = NSOpenPanel::openPanel(self.mtm());
        p.setCanChooseFiles(false);
        p.setCanChooseDirectories(true);
        p.setCanCreateDirectories(true);
        p.setMessage(Some(ns_string!("Choose a folder that your Macs share, such as one in iCloud Drive.")));
        let Some(folder) = chosen(&p) else { return Ok("") };
        let new = !folder.join("pst-sync.json").exists();
        let (detail, mut fields) = if new {
            ("Choose a passphrase of at least 10 characters. You need it on every Mac, and it cannot be recovered.", vec![Field::Secret("Passphrase")])
        } else {
            ("This folder is already used by Pst. Type its passphrase.", vec![Field::Secret("Passphrase")])
        };
        if new {
            fields.push(Field::Secret("Repeat it"));
        }
        let Some(typed) = form(self.mtm(), "Sync passphrase", detail, "Start Syncing", &fields) else { return Ok("") };
        if new && typed[0] != typed[1] {
            bail!("the passphrases differ");
        }
        self.background(move || {
            sync::setup(&Store::open_default()?, &folder, &typed[0])?;
            Ok("Sync is on.".into())
        });
        Ok("Working…")
    }

    fn edit_list(&self, name: &str, kind: Kind) -> Result<&'static str> {
        let mtm = self.mtm();
        let table = self.ivars().lists.borrow().iter().find(|l| l.kind == kind).map(|l| l.table.clone()).context("no such list")?;
        let at = usize::try_from(table.selectedRow()).ok();
        let Data { config: mut c, snippets } = self.data()?;
        let at = match name {
            "add" => None,
            _ if at.is_none() => bail!("select a row first"),
            _ => at,
        };
        if name == "remove" {
            let at = at.unwrap();
            match kind {
                Kind::Apps => remove(&mut c.ignore_apps, at).and_then(|_| config::set("ignore_apps", &c.ignore_apps))?,
                Kind::Patterns => remove(&mut c.ignore_patterns, at).and_then(|_| config::set("ignore_patterns", &c.ignore_patterns))?,
                Kind::Actions => remove(&mut c.ai.actions, at).and_then(|_| config::set_actions(&c.ai.actions))?,
                Kind::Hooks => remove(&mut c.hooks, at).and_then(|_| config::set_hooks(&c.hooks))?,
                Kind::Snippets => Store::open_default()?.delete_snippet(&snippets.get(at).context("select a row first")?.0)?,
            }
            return Ok("Removed.");
        }
        let button = if at.is_some() { "Save" } else { "Add" };
        match kind {
            Kind::Apps => {
                let p = NSOpenPanel::openPanel(mtm);
                p.setDirectoryURL(Some(&NSURL::fileURLWithPath(ns_string!("/Applications"))));
                p.setMessage(Some(ns_string!("Choose an app whose copies are never recorded.")));
                let Some(path) = chosen(&p) else { return Ok("") };
                let bundle = NSBundle::bundleWithPath(&NSString::from_str(&path.to_string_lossy()));
                let id = bundle.and_then(|b| b.bundleIdentifier()).context("that is not an app")?.to_string();
                if !c.ignore_apps.contains(&id) {
                    put(&mut c.ignore_apps, at, id);
                }
                config::set("ignore_apps", &c.ignore_apps)?;
            }
            Kind::Patterns => {
                let old = at.and_then(|n| c.ignore_patterns.get(n).cloned()).unwrap_or_default();
                let Some(v) = form(mtm, "Never record text that matches", "A regular expression, such as ^CONFIDENTIAL", button, &[Field::Line("Pattern", &old)]) else { return Ok("") };
                if v[0].is_empty() {
                    bail!("an empty pattern would match everything");
                }
                put(&mut c.ignore_patterns, at, v[0].clone());
                config::set("ignore_patterns", &c.ignore_patterns)?;
            }
            Kind::Snippets => {
                let (n, b) = at.and_then(|n| snippets.get(n).cloned()).unwrap_or_default();
                let detail = "Type ; in the history window to find it. {date}, {time}, {datetime} and {clipboard} are filled in when you paste.";
                let Some(v) = form(mtm, "Snippet", detail, button, &[Field::Line("Name", &n), Field::Text("Text", &b)]) else { return Ok("") };
                let name = v[0].trim();
                if v[1].is_empty() {
                    bail!("the snippet has no text");
                }
                if name != n && snippets.iter().any(|s| s.0 == name) {
                    bail!("there is already a snippet named {name:?}");
                }
                let mut store = Store::open_default()?;
                store.set_snippet(name, &v[1])?;
                if at.is_some() && name != n {
                    store.delete_snippet(&n)?;
                }
            }
            Kind::Actions => {
                let old = at.and_then(|n| c.ai.actions.get(n).cloned()).unwrap_or(AiAction { name: String::new(), prompt: String::new() });
                let fields = [Field::Line("Name", &old.name), Field::Text("Instructions for the model", &old.prompt)];
                let Some(v) = form(mtm, "AI action", "The model gets these instructions and the selected item.", button, &fields) else { return Ok("") };
                let new = AiAction { name: v[0].trim().into(), prompt: v[1].trim().into() };
                add_action(&mut c.ai.actions, at, new)?;
                config::set_actions(&c.ai.actions)?;
            }
            Kind::Hooks => {
                let old = at.and_then(|n| c.hooks.get(n).cloned()).unwrap_or(Hook { matches: String::new(), app: String::new(), run: String::new(), replace: false });
                let fields = [
                    Field::Line("Shell command, which gets the text on standard input", &old.run),
                    Field::Line("Only for text that matches this regular expression (optional)", &old.matches),
                    Field::Line("Only for copies from this app's bundle ID (optional)", &old.app),
                    Field::Check("Store the command's output instead of the original", old.replace),
                ];
                let Some(v) = form(mtm, "Run a command after each copy", "Hooks never see items detected as secrets.", button, &fields) else { return Ok("") };
                if v[0].trim().is_empty() {
                    bail!("the hook has no command");
                }
                put(&mut c.hooks, at, Hook { run: v[0].clone(), matches: v[1].clone(), app: v[2].trim().into(), replace: v[3] == "true" });
                config::set_hooks(&c.hooks)?;
            }
        }
        Ok("Saved.")
    }

    // ---- hotkeys ----

    fn record(&self, key: &str) {
        self.stop_recording();
        // The current hotkeys would otherwise catch the key press.
        with_app(|a| a.release_hotkeys());
        let handler = RcBlock::new(|e: NonNull<NSEvent>| {
            with_app(|a| a.settings().recorded(unsafe { e.as_ref() }));
            std::ptr::null_mut()
        });
        let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) };
        self.ivars().recording.replace(monitor.map(|m| (key.to_owned(), m)));
    }

    fn stop_recording(&self) -> Option<String> {
        let (key, monitor) = self.ivars().recording.take()?;
        unsafe { NSEvent::removeMonitor(&monitor) };
        with_app(|a| a.register_hotkeys().unwrap_or_else(|e| a.report(&format!("{e:#}"))));
        Some(key)
    }

    fn recorded(&self, e: &NSEvent) {
        const ESC: u16 = 53;
        let flags = e.modifierFlags();
        let mut keys: Vec<&str> = vec![];
        for (flag, name) in [
            (NSEventModifierFlags::Control, "ctrl"),
            (NSEventModifierFlags::Option, "alt"),
            (NSEventModifierFlags::Shift, "shift"),
            (NSEventModifierFlags::Command, "cmd"),
        ] {
            if flags.contains(flag) {
                keys.push(name);
            }
        }
        if e.keyCode() == ESC && keys.is_empty() {
            self.stop_recording();
            return self.finish(Ok(""));
        }
        let Some(name) = key_name(e.keyCode()) else { return self.note("This key cannot be used.") };
        // Without one of these, the hotkey would block normal typing.
        let safe = keys.iter().any(|k| *k != "shift") || (name.len() > 1 && name.starts_with('f'));
        if !safe {
            return self.note("Add ⌃, ⌥ or ⌘ to the key.");
        }
        keys.push(name);
        let hotkey = keys.join("+");
        if let Some(setting) = self.stop_recording() {
            self.finish(config::set(&setting, &[hotkey]).map(|_| "Saved."));
        }
    }

    // ---- layout ----

    fn build(&self) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), ui::rect(0.0, 0.0, W, H), style, NSBackingStoreType::Buffered, false)
        };
        unsafe { w.setReleasedWhenClosed(false) };
        w.setTitle(ns_string!("Pst Settings"));
        w.setDelegate(Some(ProtocolObject::from_ref(self)));
        let content = w.contentView().expect("a content view");
        let tabs = NSTabView::initWithFrame(NSTabView::alloc(mtm), ui::rect(12.0, 34.0, W - 24.0, H - 42.0));
        content.addSubview(&tabs);
        let status = ui::label(mtm, ui::rect(18.0, 10.0, W - 36.0, 18.0), 12.0);
        content.addSubview(&status);
        let _ = self.ivars().status.set(status);

        let size = tabs.contentRect().size;
        let page = |title: &str, fill: &dyn Fn(&mut Page)| {
            let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
            let mut p = Page { s: self, view, w: size.width - 32.0, y: size.height - 14.0 };
            fill(&mut p);
            let item = unsafe { NSTabViewItem::initWithIdentifier(NSTabViewItem::alloc(), None) };
            item.setLabel(&NSString::from_str(title));
            item.setView(Some(&p.view));
            tabs.addTabViewItem(&item);
        };
        page("General", &|p| {
            p.hotkey("hotkey", "Open the history:");
            p.hotkey("sequence_hotkey", "Take the next queued item:");
            p.gap();
            p.check("paste_automatically", "Also paste the item into the active app when I choose it");
            p.text("When this is off, Pst copies the item and you press ⌘V. When it is on, Pst needs the Accessibility permission.", 2);
            p.buttons(&[("command:access", "Allow Pasting…")]);
            p.check("login", "Launch at login");
            p.gap();
            p.text("All settings are also in a text file, and can be changed with the pst command.", 1);
            p.buttons(&[("command:config", "Open Settings File"), ("reset", "Restore Defaults…")]);
            p.gap();
            p.text(
                &format!(
                    "Pst {}. Free software under the GNU General Public License, version 3. It comes with absolutely no warranty. You may share and change it under that license.",
                    env!("CARGO_PKG_VERSION")
                ),
                2,
            );
        });
        page("History", &|p| {
            p.field("max_items", "Keep at most", 70.0, "items");
            p.field("max_age_days", "Remove items after", 70.0, "days without use (0 keeps them)");
            p.field("max_item_mb", "Skip copies larger than", 70.0, "MB");
            p.text("Pinned items and collections are never removed.", 1);
            p.gap();
            p.check("capture_images", "Record images");
            p.check("ocr", "Make text in images searchable");
            p.check("capture_files", "Record files");
            p.check("capture_rich_text", "Keep formatting, such as bold text and links");
            p.gap();
            p.buttons(&[("command:clear", "Clear History…"), ("clear-all", "Delete Everything…")]);
        });
        page("Privacy", &|p| {
            p.popup("secrets", "API keys and card numbers:");
            p.field("secret_expiry_minutes", "Delete hidden ones after", 60.0, "minutes");
            p.check("encrypt", "Encrypt the history with a key in my keychain");
            p.gap();
            p.list(Kind::Apps, "Never record copies from these apps:", 104.0, false);
            p.list(Kind::Patterns, "Never record text that matches these regular expressions:", 70.0, true);
        });
        page("Snippets", &|p| {
            p.text("Texts you use often. Type ; in the history window to find and paste them.", 1);
            p.list(Kind::Snippets, "Snippets:", 300.0, true);
        });
        page("AI", &|p| {
            p.check("ai.enabled", "Offer AI actions for the selected item");
            p.text("Actions run on this Mac through Ollama. Nothing is sent over the network, and secrets are skipped.", 1);
            p.combo("ai.model", "Model:");
            p.state("ai-state");
            p.buttons(&[("models", "Check Again"), ("download", "Download…")]);
            p.field("ai.url", "Ollama address:", 220.0, "");
            p.list(Kind::Actions, "Actions:", 150.0, true);
        });
        page("Automation", &|p| {
            p.list(Kind::Hooks, "Hooks run a shell command whenever you copy something:", 150.0, true);
            p.gap();
            p.text("Scripts: any executable file in the scripts folder becomes an action in the ⌘K menu. It gets the text on standard input and prints the result.", 2);
            p.buttons(&[("command:scripts", "Open Scripts Folder")]);
            p.gap();
            p.text("AI agents: a skill teaches Claude Code, Codex, Cursor and others to use your history carefully. What an agent reads is sent to the AI service behind it.", 2);
            p.state("skill");
            p.buttons(&[("skill-install", "Install Skill"), ("skill-remove", "Remove Skill")]);
        });
        page("Sync", &|p| {
            p.state("sync-state");
            p.buttons(&[("sync-setup", "Choose Folder…"), ("sync-now", "Sync Now"), ("sync-off", "Turn Off")]);
            p.gap();
            p.text("Pst syncs through any folder your Macs share, such as one in iCloud Drive or Dropbox. Everything in it is encrypted with your passphrase first. Secrets, copied files, pins, collections and snippets are not synced.", 3);
        });
        let _ = self.ivars().tabs.set(tabs);
        w
    }
}

struct Page<'a> {
    s: &'a Settings,
    view: Retained<NSView>,
    w: f64,
    /// Where the next control starts, counted from the bottom as AppKit does.
    y: f64,
}

const LEFT: f64 = 16.0;
const LABEL: f64 = 190.0;

impl Page<'_> {
    fn place(&mut self, height: f64) -> f64 {
        self.y -= height;
        self.y
    }

    fn gap(&mut self) {
        self.y -= 10.0;
    }

    fn add(&self, key: &str, c: Retained<NSControl>) {
        c.setIdentifier(Some(&NSString::from_str(key)));
        self.view.addSubview(&c);
        self.s.ivars().controls.borrow_mut().push((key.into(), c));
    }

    fn label(&self, text: &str, y: f64) {
        let l = NSTextField::labelWithString(&NSString::from_str(text), self.s.mtm());
        l.setFrame(ui::rect(LEFT, y, LABEL, 18.0));
        l.setAlignment(NSTextAlignment::Right);
        self.view.addSubview(&l);
    }

    fn text(&mut self, text: &str, lines: usize) {
        let h = lines as f64 * 15.0 + 2.0;
        let y = self.place(h + 6.0);
        let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), self.s.mtm());
        l.setFrame(ui::rect(LEFT, y + 4.0, self.w, h));
        l.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        l.setTextColor(Some(&NSColor::secondaryLabelColor()));
        self.view.addSubview(&l);
    }

    /// A line of text that changes.
    fn state(&mut self, key: &str) {
        let y = self.place(26.0);
        let l = ui::label(self.s.mtm(), ui::rect(LEFT, y + 4.0, self.w, 18.0), 12.5);
        self.add(key, l.into_super());
    }

    fn check(&mut self, key: &str, title: &str) {
        let y = self.place(26.0);
        let b = unsafe { NSButton::checkboxWithTitle_target_action(&NSString::from_str(title), Some(self.s), Some(sel!(changed:)), self.s.mtm()) };
        b.setFrame(ui::rect(LEFT, y + 3.0, self.w, 20.0));
        self.add(key, b.into_super());
    }

    fn named(&self, c: &NSControl, label: &str) {
        c.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        unsafe {
            c.setTarget(Some(self.s));
            c.setAction(Some(sel!(changed:)));
        }
    }

    fn field(&mut self, key: &str, label: &str, width: f64, unit: &str) {
        let y = self.place(30.0);
        self.label(label, y + 5.0);
        let f = NSTextField::initWithFrame(NSTextField::alloc(self.s.mtm()), ui::rect(LEFT + LABEL + 8.0, y + 3.0, width, 22.0));
        self.named(&f, label);
        if let Some(c) = f.cell() {
            c.setSendsActionOnEndEditing(true);
        }
        if !unit.is_empty() {
            let u = NSTextField::labelWithString(&NSString::from_str(unit), self.s.mtm());
            let x = LEFT + LABEL + 16.0 + width;
            u.setFrame(ui::rect(x, y + 5.0, self.w - x + LEFT, 18.0));
            self.view.addSubview(&u);
        }
        self.add(key, f.into_super());
    }

    fn combo(&mut self, key: &str, label: &str) {
        let y = self.place(32.0);
        self.label(label, y + 6.0);
        let b = NSComboBox::initWithFrame(NSComboBox::alloc(self.s.mtm()), ui::rect(LEFT + LABEL + 8.0, y + 2.0, 220.0, 26.0));
        self.named(&b, label);
        b.setCompletes(true);
        if let Some(c) = b.cell() {
            c.setSendsActionOnEndEditing(true);
        }
        self.add(key, b.into_super().into_super());
    }

    fn popup(&mut self, key: &str, label: &str) {
        let y = self.place(32.0);
        self.label(label, y + 6.0);
        let b = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(self.s.mtm()), ui::rect(LEFT + LABEL + 6.0, y + 2.0, 260.0, 26.0), false);
        SECRETS.iter().for_each(|o| b.addItemWithTitle(&NSString::from_str(o.1)));
        self.named(&b, label);
        self.add(key, b.into_super().into_super());
    }

    fn button(&self, command: &str, title: &str, x: f64, y: f64, width: Option<f64>) -> Retained<NSButton> {
        let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(self.s), Some(sel!(pressed:)), self.s.mtm()) };
        b.sizeToFit();
        b.setFrame(ui::rect(x, y, width.unwrap_or(b.frame().size.width), 28.0));
        b.setIdentifier(Some(&NSString::from_str(command)));
        self.view.addSubview(&b);
        b
    }

    fn buttons(&mut self, all: &[(&str, &str)]) {
        let y = self.place(36.0);
        let mut x = LEFT - 4.0;
        for (command, title) in all {
            x += self.button(command, title, x, y + 4.0, None).frame().size.width + 6.0;
        }
    }

    fn hotkey(&mut self, key: &str, label: &str) {
        let y = self.place(34.0);
        self.label(label, y + 7.0);
        let b = self.button(&format!("record:{key}"), "", LEFT + LABEL + 4.0, y + 2.0, Some(170.0));
        b.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        self.s.ivars().controls.borrow_mut().push((key.into(), b.into_super()));
    }

    fn list(&mut self, kind: Kind, label: &str, height: f64, edit: bool) {
        let mtm = self.s.mtm();
        let y = self.place(22.0);
        let l = NSTextField::labelWithString(&NSString::from_str(label), mtm);
        l.setFrame(ui::rect(LEFT, y, self.w, 18.0));
        self.view.addSubview(&l);
        let y = self.place(height);
        let frame = ui::rect(LEFT, y, self.w, height);
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), frame);
        let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("row"));
        column.setWidth(self.w - 40.0);
        table.addTableColumn(&column);
        table.setHeaderView(None);
        table.setRowHeight(20.0);
        table.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
        table.setIdentifier(Some(&NSString::from_str(&format!("edit:{}", kind.name()))));
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(self.s)));
            table.setDelegate(Some(ProtocolObject::from_ref(self.s)));
            if edit {
                table.setTarget(Some(self.s));
                table.setDoubleAction(Some(sel!(pressed:)));
            }
        }
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setDocumentView(Some(&table));
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(NSBorderType::BezelBorder);
        self.view.addSubview(&scroll);
        self.s.ivars().lists.borrow_mut().push(List { kind, table, rows: vec![] });
        let n = kind.name();
        let (add, remove, change) = (format!("add:{n}"), format!("remove:{n}"), format!("edit:{n}"));
        let mut all = vec![(add.as_str(), "Add…"), (remove.as_str(), "Remove")];
        if edit {
            all.push((change.as_str(), "Edit…"));
        }
        self.buttons(&all);
    }
}

/// A setting as text.
fn current(c: &Config, key: &str) -> String {
    match config::get(c, key) {
        Ok(toml::Value::String(s)) => s,
        Ok(v) => v.to_string(),
        Err(_) => String::new(),
    }
}

fn rows(kind: Kind, d: &Data) -> Vec<String> {
    let line = |s: &str| search::title(&Item { text: s.into(), ..Item::blank() }, 90);
    match kind {
        Kind::Apps => d.config.ignore_apps.iter().map(|id| app_name(id).map_or(id.clone(), |n| format!("{n}  ({id})"))).collect(),
        Kind::Patterns => d.config.ignore_patterns.clone(),
        Kind::Snippets => d.snippets.iter().map(|(n, b)| format!("{n}:  {}", line(b))).collect(),
        Kind::Actions => d.config.ai.actions.iter().map(|a| format!("{}:  {}", a.name, line(&a.prompt))).collect(),
        Kind::Hooks => d.config.hooks.iter().map(describe_hook).collect(),
    }
}

pub fn describe_hook(h: &Hook) -> String {
    let mut s = h.run.clone();
    for (label, v) in [("matches", &h.matches), ("app", &h.app)] {
        if !v.is_empty() {
            s += &format!("   [{label} {v}]");
        }
    }
    if h.replace { s + "   [replaces]" } else { s }
}

fn app_name(id: &str) -> Option<String> {
    let url = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(id))?;
    Some(std::path::Path::new(&url.path()?.to_string()).file_stem()?.to_string_lossy().into_owned())
}

fn chosen(p: &NSOpenPanel) -> Option<std::path::PathBuf> {
    if p.runModal() != NSModalResponseOK {
        return None;
    }
    p.URLs().firstObject()?.path().map(|p| p.to_string().into())
}

fn put<T>(list: &mut Vec<T>, at: Option<usize>, new: T) {
    match at.and_then(|n| list.get_mut(n)) {
        Some(old) => *old = new,
        None => list.push(new),
    }
}

fn remove<T>(list: &mut Vec<T>, at: usize) -> Result<T> {
    if at >= list.len() {
        bail!("select a row first");
    }
    Ok(list.remove(at))
}

/// Adds an AI action, or replaces the one at `at`. Names are how actions are chosen.
pub fn add_action(all: &mut Vec<AiAction>, at: Option<usize>, new: AiAction) -> Result<()> {
    if new.name.is_empty() || new.prompt.is_empty() {
        bail!("an action needs a name and instructions");
    }
    if all.iter().enumerate().any(|(n, a)| Some(n) != at && a.name.eq_ignore_ascii_case(&new.name)) {
        bail!("there is already an action named {:?}", new.name);
    }
    put(all, at, new);
    Ok(())
}

/// The physical key's name, as the hotkey settings spell it.
fn key_name(code: u16) -> Option<&'static str> {
    const ROW: [&str; 51] = [
        "a", "s", "d", "f", "h", "g", "z", "x", "c", "v", "", "b", "q", "w", "e", "r", "y", "t", "1", "2", "3", "4", "6", "5", "=", "9", "7",
        "-", "8", "0", "]", "o", "u", "[", "i", "p", "enter", "l", "j", "'", "k", ";", "\\", ",", "/", "n", "m", ".", "tab", "space", "`",
    ];
    let name = match code {
        0..=50 => ROW[code as usize],
        122 => "f1",
        120 => "f2",
        99 => "f3",
        118 => "f4",
        96 => "f5",
        97 => "f6",
        98 => "f7",
        100 => "f8",
        101 => "f9",
        109 => "f10",
        103 => "f11",
        111 => "f12",
        123 => "left",
        124 => "right",
        125 => "down",
        126 => "up",
        _ => "",
    };
    Some(name).filter(|n| !n.is_empty())
}

/// `ctrl+shift+v` as `⌃⇧V`.
pub fn pretty(hotkey: &str) -> String {
    let part = |p: &str| match p.trim().to_lowercase().as_str() {
        "ctrl" | "control" => "⌃".into(),
        "alt" | "option" => "⌥".into(),
        "shift" => "⇧".into(),
        "cmd" | "command" | "super" => "⌘".into(),
        "enter" => "↩".into(),
        "tab" => "⇥".into(),
        "space" => "Space".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        k => k.to_uppercase(),
    };
    hotkey.split('+').map(part).collect()
}

pub enum Field<'a> {
    Line(&'a str, &'a str),
    Text(&'a str, &'a str),
    Secret(&'a str),
    Check(&'a str, bool),
}

/// Shows a dialog and returns the value of each field, or `None` if it was cancelled.
pub fn form(mtm: MainThreadMarker, title: &str, detail: &str, button: &str, fields: &[Field]) -> Option<Vec<String>> {
    const WIDTH: f64 = 380.0;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.addButtonWithTitle(&NSString::from_str(button));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    let height = |f: &Field| match f {
        Field::Line(..) | Field::Secret(_) => 50.0,
        Field::Text(..) => 128.0,
        Field::Check(..) => 28.0,
    };
    let mut y: f64 = fields.iter().map(height).sum();
    let view = NSView::initWithFrame(NSView::alloc(mtm), ui::rect(0.0, 0.0, WIDTH, y));
    let mut read: Vec<Box<dyn Fn() -> String>> = vec![];
    let mut first: Option<Retained<NSView>> = None;
    for f in fields {
        let top = y;
        y -= height(f);
        if let Field::Line(name, _) | Field::Text(name, _) | Field::Secret(name) = f {
            let l = ui::label(mtm, ui::rect(0.0, top - 18.0, WIDTH, 16.0), 11.0);
            l.setStringValue(&NSString::from_str(name));
            view.addSubview(&l);
        }
        let input: Retained<NSView> = match f {
            Field::Line(name, v) => {
                let t = NSTextField::initWithFrame(NSTextField::alloc(mtm), ui::rect(0.0, y + 6.0, WIDTH, 24.0));
                t.setStringValue(&NSString::from_str(v));
                t.setAccessibilityLabel(Some(&NSString::from_str(name)));
                let r = t.clone();
                read.push(Box::new(move || r.stringValue().to_string()));
                t.into_super().into_super()
            }
            Field::Secret(name) => {
                let t = NSSecureTextField::initWithFrame(NSSecureTextField::alloc(mtm), ui::rect(0.0, y + 6.0, WIDTH, 24.0));
                t.setAccessibilityLabel(Some(&NSString::from_str(name)));
                let r = t.clone();
                read.push(Box::new(move || r.stringValue().to_string()));
                t.into_super().into_super().into_super()
            }
            Field::Text(name, v) => {
                let scroll = NSTextView::scrollableTextView(mtm);
                scroll.setFrame(ui::rect(0.0, y + 6.0, WIDTH, 102.0));
                scroll.setBorderType(NSBorderType::BezelBorder);
                let t = scroll.documentView().and_then(|d| d.downcast::<NSTextView>().ok()).expect("a text view");
                t.setRichText(false);
                // Typed text must stay as it is, for code and commands.
                t.setAutomaticQuoteSubstitutionEnabled(false);
                t.setAutomaticDashSubstitutionEnabled(false);
                t.setAutomaticTextReplacementEnabled(false);
                t.setFont(Some(&NSFont::systemFontOfSize(13.0)));
                t.setString(&NSString::from_str(v));
                t.setAccessibilityLabel(Some(&NSString::from_str(name)));
                read.push(Box::new(move || t.string().to_string()));
                scroll.into_super()
            }
            Field::Check(name, on) => {
                let b = unsafe { NSButton::checkboxWithTitle_target_action(&NSString::from_str(name), None, None, mtm) };
                b.setFrame(ui::rect(0.0, y + 4.0, WIDTH, 20.0));
                b.setState(if *on { NSControlStateValueOn } else { NSControlStateValueOff });
                let r = b.clone();
                read.push(Box::new(move || (r.state() == NSControlStateValueOn).to_string()));
                b.into_super().into_super()
            }
        };
        view.addSubview(&input);
        first.get_or_insert(input);
    }
    if let Some(f) = &first {
        alert.setAccessoryView(Some(&view));
        alert.window().setInitialFirstResponder(Some(f));
    }
    let ok = alert.runModal() == NSAlertFirstButtonReturn;
    ok.then(|| read.iter().map(|r| r()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::HotKey;

    #[test]
    fn recorded_keys_are_valid_hotkeys() {
        let names: Vec<_> = (0..128).filter_map(key_name).collect();
        assert_eq!(names.len(), 66);
        for n in names {
            assert!(format!("ctrl+{n}").parse::<HotKey>().is_ok(), "{n}");
        }
        assert_eq!(pretty("ctrl+shift+v"), "⌃⇧V");
        assert_eq!(pretty("cmd+space"), "⌘Space");
    }

    #[test]
    fn action_names_stay_unique() {
        let a = |n: &str| AiAction { name: n.into(), prompt: "x".into() };
        let mut all = vec![a("One"), a("Two")];
        assert!(add_action(&mut all, None, a("one")).is_err());
        assert!(add_action(&mut all, Some(0), a("two")).is_err());
        add_action(&mut all, Some(0), a("ONE")).unwrap();
        add_action(&mut all, None, a("Three")).unwrap();
        assert_eq!(all.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["ONE", "Two", "Three"]);
    }
}
