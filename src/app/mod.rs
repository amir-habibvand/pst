//! The menu bar app: records copies, shows the history window and puts items back on the clipboard.
// Commands end early with `return Ok(self.something())` to stay one line each.
#![allow(clippy::unit_arg)]
mod highlight;
pub mod settings;
mod ui;
mod worker;

use crate::{
    config::{self, Config},
    mac::{keyboard, login, pasteboard},
    search,
    store::{Item, Kind, Store, now},
    transform,
};
use anyhow::{Context, Result, bail};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    fs::File,
    sync::mpsc::{Receiver, Sender, channel},
    time::SystemTime,
};
use settings::Settings;
use ui::{RowInfo, Ui};
use worker::{Action, Event, Job};

const KEYS: &str = "⇧↩ plain   ⇥ mark   ⌘K actions   ⌘P pin   ⌘⌫ delete   ; snippets";
const POLL: f64 = 0.3;

enum Row {
    /// Index into `items`.
    Item(usize),
    Snippet(String, String),
}

pub struct State {
    store: Store,
    config: RefCell<Config>,
    config_time: Cell<Option<SystemTime>>,
    items: RefCell<Vec<Item>>,
    rows: RefCell<Vec<Row>>,
    marked: RefCell<Vec<i64>>,
    queue: RefCell<VecDeque<i64>>,
    /// The queue pastes itself to the end instead of waiting for the hotkey.
    burst: Cell<bool>,
    revealed: Cell<Option<i64>>,
    changes: Cell<isize>,
    empty_ticks: Cell<u8>,
    version: Cell<i64>,
    request: RefCell<Option<String>>,
    settings: OnceCell<Retained<Settings>>,
    skip_next: Cell<bool>,
    dialog: Cell<bool>,
    target: RefCell<Option<Retained<NSRunningApplication>>>,
    ui: OnceCell<Ui>,
    status_item: OnceCell<Retained<NSStatusItem>>,
    hotkeys: OnceCell<GlobalHotKeyManager>,
    /// The registered keys: open the history, and take the next queued item.
    keys: RefCell<Vec<HotKey>>,
    jobs: Sender<Job>,
    events: Receiver<Event>,
    sender: Sender<Event>,
    _lock: File,
}

thread_local!(static APP: OnceCell<Retained<Delegate>> = const { OnceCell::new() });

pub(crate) fn with_app<T>(f: impl FnOnce(&Delegate) -> T) -> Option<T> {
    let app = APP.with(|a| a.get().cloned())?;
    Some(f(&app))
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PstDelegate"]
    #[ivars = State]
    pub struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _n: &NSNotification) {
            self.start();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.show();
            false
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidResignKey:))]
        fn resigned(&self, _n: &NSNotification) {
            if !self.ivars().dialog.get() {
                self.hide();
            }
        }
    }

    unsafe impl NSControlTextEditingDelegate for Delegate {
        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, _n: &NSNotification) {
            self.filter(None);
        }
    }

    unsafe impl NSTextFieldDelegate for Delegate {}

    unsafe impl NSTableViewDataSource for Delegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn row_count(&self, _t: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for Delegate {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn row_view(&self, _t: &NSTableView, _c: Option<&NSTableColumn>, row: isize) -> Option<Retained<NSView>> {
            self.row_view_(row as usize)
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selected(&self, _n: &NSNotification) {
            self.preview();
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_opens(&self, menu: &NSMenu) {
            self.fill_status_menu(menu);
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick_(&self, _t: &AnyObject) {
            self.tick();
        }

        #[unsafe(method(sendPaste:))]
        fn send_paste(&self, _o: Option<&AnyObject>) {
            if let Err(e) = keyboard::send_paste() {
                self.report(&format!("{e:#}"));
            } else if self.ivars().burst.get() {
                // Apps read the clipboard some time after the key press.
                self.later(sel!(pasteNext:), 0.25);
            }
        }

        #[unsafe(method(resetIcon:))]
        fn reset_icon(&self, _o: Option<&AnyObject>) {
            self.update_icon();
        }

        #[unsafe(method(pasteNext:))]
        fn paste_next_(&self, _o: Option<&AnyObject>) {
            self.paste_next();
        }

        #[unsafe(method(rowDoubleClicked:))]
        fn double_clicked(&self, _o: Option<&AnyObject>) {
            self.paste(self.selected_row(), false);
        }

        #[unsafe(method(menuChosen:))]
        fn menu_chosen(&self, item: &NSMenuItem) {
            if let Some(c) = item.representedObject().and_then(|o| o.downcast::<NSString>().ok()) {
                self.command(&c.to_string());
            }
        }
    }
);

/// Starts the app and returns when it quits.
pub fn run() -> Result<()> {
    let mtm = MainThreadMarker::new().context("the app must start on the main thread")?;
    let store = Store::open_default()?;
    let lock = File::create(config::data_dir()?.join("app.lock"))?;
    if lock.try_lock().is_err() {
        // Another copy is running, so open its window instead.
        return send(&store, "show");
    }
    let (config, problem) = match Config::load() {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("Using default settings: {e:#}"))),
    };
    // Fails here, before anything is recorded, if the encryption key is missing.
    store.items()?;
    let (jobs, inbox) = channel();
    let (sender, events) = channel();
    if let Some(p) = problem {
        let _ = sender.send(Event::Status(p));
    }
    let (s, c, e) = (Store::open_default()?, config.clone(), sender.clone());
    std::thread::spawn(move || worker::history(s, c, inbox, e));
    let (s, e) = (Store::open_default()?, sender.clone());
    std::thread::spawn(move || worker::sync_loop(s, e));
    let (s, e) = (Store::open_default()?, sender.clone());
    std::thread::spawn(move || worker::recognize_loop(s, e));

    let state = State {
        request: RefCell::new(store.meta("request")?),
        settings: OnceCell::new(),
        keys: RefCell::default(),
        version: Cell::new(store.version()),
        store,
        config: RefCell::new(config),
        config_time: Cell::new(config_time()),
        items: RefCell::default(),
        rows: RefCell::default(),
        marked: RefCell::default(),
        queue: RefCell::default(),
        burst: Cell::new(false),
        revealed: Cell::new(None),
        // What is already on the clipboard was copied before Pst started.
        changes: Cell::new(pasteboard::general().changeCount()),
        empty_ticks: Cell::new(0),
        skip_next: Cell::new(false),
        dialog: Cell::new(false),
        target: RefCell::default(),
        ui: OnceCell::new(),
        status_item: OnceCell::new(),
        hotkeys: OnceCell::new(),
        jobs,
        events,
        sender,
        _lock: lock,
    };
    let this = Delegate::alloc(mtm).set_ivars(state);
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    APP.with(|a| a.set(delegate.clone())).ok();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    Ok(())
}

/// Whether the menu bar app is running.
pub fn running() -> Result<bool> {
    let lock = File::create(config::data_dir()?.join("app.lock"))?;
    Ok(lock.try_lock().is_err())
}

/// Asks the running app to do something. It looks for requests a few times per second.
pub fn request(store: &Store, command: &str) -> Result<()> {
    if !running()? {
        bail!("Pst is not running; start it with `pst start`");
    }
    send(store, command)
}

fn send(store: &Store, command: &str) -> Result<()> {
    // The time makes a repeated request different from the last one.
    store.set_meta("request", Some(&format!("{} {command}", now())))
}

fn config_time() -> Option<SystemTime> {
    std::fs::metadata(config::config_path().ok()?).ok()?.modified().ok()
}

impl Delegate {
    fn ui(&self) -> &Ui {
        self.ivars().ui.get_or_init(|| ui::build(self.mtm(), self))
    }

    pub(crate) fn settings(&self) -> &Settings {
        self.ivars().settings.get_or_init(|| Settings::new(self.mtm()))
    }

    fn row_view_(&self, index: usize) -> Option<Retained<NSView>> {
        let s = self.ivars();
        let (rows, items, marked) = (s.rows.borrow(), s.items.borrow(), s.marked.borrow());
        let info = match rows.get(index)? {
            Row::Item(n) => {
                let i = items.get(*n)?;
                let mark = marked.iter().position(|m| *m == i.id).map(|p| p + 1);
                RowInfo { title: ui::title(i), item: Some(i), marked: mark, index }
            }
            Row::Snippet(name, _) => RowInfo { title: name.clone(), item: None, marked: None, index },
        };
        Some(ui::row(self.mtm(), info))
    }

    fn start(&self) {
        let s = self.ivars();
        self.ui();
        #[cfg(debug_assertions)]
        if let Ok(path) = std::env::var("PST_SNAPSHOT") {
            return self.snapshot(&path);
        }
        #[cfg(debug_assertions)]
        self.pose();
        self.add_edit_menu();
        let bar = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        bar.setMenu(Some(&menu));
        let _ = s.status_item.set(bar);
        self.update_icon();
        if let Err(e) = self.register_hotkeys() {
            self.report(&format!("Hotkeys do not work: {e:#}"));
        }
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(POLL, self, sel!(tick:), None, true)
        };
        // Common modes keep recording while a menu is open.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    }

    /// The menu is never visible, but it gives text fields their usual shortcuts.
    fn add_edit_menu(&self) {
        let mtm = self.mtm();
        let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
        for (title, action, key) in [
            ("Undo", sel!(undo:), "z"),
            ("Redo", sel!(redo:), "Z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
            ("Close", sel!(performClose:), "w"),
        ] {
            unsafe { edit.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::from_str(key)) };
        }
        let (bar, holder) = (NSMenu::new(mtm), NSMenuItem::new(mtm));
        holder.setSubmenu(Some(&edit));
        bar.addItem(&holder);
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
    }

    pub(crate) fn release_hotkeys(&self) {
        let old = self.ivars().keys.take();
        if let Some(m) = self.ivars().hotkeys.get() {
            old.into_iter().for_each(|k| drop(m.unregister(k)));
        }
    }

    pub(crate) fn register_hotkeys(&self) -> Result<()> {
        let s = self.ivars();
        self.release_hotkeys();
        let c = s.config.borrow();
        let open: HotKey = c.hotkey.parse().with_context(|| format!("{:?} is not a hotkey", c.hotkey))?;
        let next: HotKey = c.sequence_hotkey.parse().with_context(|| format!("{:?} is not a hotkey", c.sequence_hotkey))?;
        if s.hotkeys.get().is_none() {
            let _ = s.hotkeys.set(GlobalHotKeyManager::new()?);
        }
        let manager = s.hotkeys.get().expect("just set");
        for (key, name) in [(open, &c.hotkey), (next, &c.sequence_hotkey)] {
            manager.register(key).with_context(|| format!("another app may be using {name}"))?;
            s.keys.borrow_mut().push(key);
        }
        // Carbon calls this on the main thread, where APP lives.
        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state() == HotKeyState::Pressed {
                with_app(|a| a.hotkey(e.id()));
            }
        }));
        Ok(())
    }

    fn hotkey(&self, id: u32) {
        let at = self.ivars().keys.borrow().iter().position(|k| k.id() == id);
        if at == Some(0) {
            if self.ui().panel.isVisible() { self.hide() } else { self.show() }
        } else if at == Some(1) {
            self.ivars().burst.set(false);
            self.paste_next();
        }
    }

    // ---- recording ----

    fn paused(&self) -> bool {
        let until = self.ivars().store.meta("paused_until").ok().flatten().and_then(|v| v.parse::<i64>().ok());
        until.is_some_and(|u| u > now())
    }

    fn tick(&self) {
        let s = self.ivars();
        self.record();
        let mut changed = false;
        while let Ok(e) = s.events.try_recv() {
            match e {
                Event::Changed => changed = true,
                Event::Made(id) => {
                    let _ = s.store.touch(id);
                    if self.ui().panel.isVisible() {
                        self.ui().search.setStringValue(ns_string!(""));
                        self.reload(Some(id));
                        self.ui().set_status(&format!("Done. Press ↩ to {} the result.", self.verb()));
                    }
                }
                Event::Status(m) => self.report(&m),
                Event::Settings(m) => {
                    self.settings().refresh();
                    self.settings().note(&m);
                    if self.settings().visible() {
                        self.settings().find_models();
                    }
                }
                Event::Models(m) => self.settings().show_models(&m),
            }
        }
        // Another process, such as the command line, wrote to the history.
        let version = s.store.version();
        if version != s.version.replace(version) {
            changed = true;
            let request = s.store.meta("request").ok().flatten();
            if request != s.request.replace(request.clone())
                && let Some((_, command)) = request.as_deref().and_then(|r| r.split_once(' ')) {
                    self.command(command);
                }
        }
        if changed {
            self.update_icon();
            if self.ui().panel.isVisible() {
                self.reload(self.selected_id());
            }
            if self.settings().visible() {
                self.settings().refresh();
            }
        }
        let time = config_time();
        if time != s.config_time.replace(time) {
            match Config::load() {
                Ok(c) => {
                    let _ = s.jobs.send(Job::Config(c.clone()));
                    let old = s.config.replace(c.clone());
                    if (&old.hotkey, &old.sequence_hotkey) != (&c.hotkey, &c.sequence_hotkey)
                        && let Err(e) = self.register_hotkeys() {
                            self.report(&format!("Hotkeys do not work: {e:#}"));
                        }
                }
                Err(e) => self.report(&format!("Settings not changed: {e:#}")),
            }
            if self.settings().visible() {
                self.settings().refresh();
            }
        }
    }

    fn record(&self) {
        let s = self.ivars();
        let pb = pasteboard::general();
        let count = pb.changeCount();
        if count == s.changes.get() {
            return;
        }
        // Some apps clear the clipboard and fill it a moment later, which does not
        // count as another change. Look again for about three seconds.
        if pasteboard::is_empty(&pb) && s.empty_ticks.get() < 10 {
            s.empty_ticks.set(s.empty_ticks.get() + 1);
            return;
        }
        s.empty_ticks.set(0);
        s.changes.set(count);
        if self.paused() || s.skip_next.take() {
            return;
        }
        let app = NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| {
            Some((a.bundleIdentifier()?.to_string(), a.localizedName().map(|n| n.to_string()).unwrap_or_default()))
        });
        let c = s.config.borrow();
        if let Some(n) = pasteboard::read(&pb, &c, app) {
            let _ = s.jobs.send(Job::Copied(n, c.clone()));
        }
    }

    // ---- history window ----

    fn show(&self) {
        let s = self.ivars();
        let ui = self.ui();
        // Records a copy made just before the hotkey, instead of at the next tick.
        self.record();
        s.target.replace(NSWorkspace::sharedWorkspace().frontmostApplication());
        s.marked.borrow_mut().clear();
        s.revealed.set(None);
        ui.search.setStringValue(ns_string!(""));
        self.reload(None);
        ui.set_status(&self.help());
        if !pasteboard::may_read(&pasteboard::general()) {
            ui.set_status("macOS limits clipboard access. Allow Pst under System Settings → Privacy & Security → Pasteboard.");
        }
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(self.mtm());
        let screen = screens.iter().find(|s| {
            let f = s.frame();
            mouse.x >= f.origin.x && mouse.x < f.origin.x + f.size.width && mouse.y >= f.origin.y && mouse.y <= f.origin.y + f.size.height
        });
        if let Some(f) = screen.or_else(|| NSScreen::mainScreen(self.mtm())).map(|s| s.visibleFrame()) {
            let x = f.origin.x + (f.size.width - ui::W) / 2.0;
            let y = f.origin.y + (f.size.height - ui::H) * 0.6;
            ui.panel.setFrameOrigin(NSPoint::new(x, y));
        }
        ui.panel.makeKeyAndOrderFront(None);
        ui.panel.makeFirstResponder(Some(&ui.search));
    }

    fn hide(&self) {
        self.ui().panel.orderOut(None);
        // Do not keep decrypted content around while the window is closed.
        self.ivars().rows.borrow_mut().clear();
        self.ivars().items.borrow_mut().clear();
        self.ivars().revealed.set(None);
        self.ui().table.reloadData();
        self.ui().preview(None, &[], false);
    }

    /// Reads the history again and selects `id`, or the first row.
    fn reload(&self, id: Option<i64>) {
        match self.ivars().store.items() {
            Ok(i) => drop(self.ivars().items.replace(i)),
            Err(e) => self.report(&format!("{e:#}")),
        }
        self.filter(id);
    }

    fn filter(&self, id: Option<i64>) {
        let s = self.ivars();
        let ui = self.ui();
        let query = ui.search.stringValue().to_string();
        let rows: Vec<Row> = if let Some(q) = query.strip_prefix(';') {
            let q = q.trim().to_lowercase();
            let all = s.store.snippets().unwrap_or_default();
            all.into_iter().filter(|(n, _)| n.to_lowercase().contains(&q)).map(|(n, b)| Row::Snippet(n, b)).collect()
        } else {
            search::search(&s.items.borrow(), &query).into_iter().map(Row::Item).collect()
        };
        let select = id
            .and_then(|id| rows.iter().position(|r| matches!(r, Row::Item(n) if s.items.borrow()[*n].id == id)))
            // Without a search the newest copy is selected, even below pinned items.
            .or_else(|| rows.iter().position(|r| matches!(r, Row::Item(n) if query.is_empty() && !s.items.borrow()[*n].pinned)))
            .unwrap_or(0);
        let any = !rows.is_empty();
        s.rows.replace(rows);
        ui.table.reloadData();
        if any {
            self.select(select);
        }
        self.preview();
    }

    fn select(&self, row: usize) {
        let t = &self.ui().table;
        t.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
        t.scrollRowToVisible(row as isize);
    }

    fn selected_row(&self) -> Option<usize> {
        usize::try_from(self.ui().table.selectedRow()).ok()
    }

    fn id_at(&self, row: Option<usize>) -> Option<i64> {
        let s = self.ivars();
        match s.rows.borrow().get(row?)? {
            Row::Item(n) => s.items.borrow().get(*n).map(|i| i.id),
            Row::Snippet(..) => None,
        }
    }

    fn selected_id(&self) -> Option<i64> {
        self.id_at(self.selected_row())
    }

    fn selected_item(&self) -> Option<Item> {
        let id = self.selected_id()?;
        self.ivars().items.borrow().iter().find(|i| i.id == id).cloned()
    }

    fn preview(&self) {
        let s = self.ivars();
        let snippet = self.selected_row().and_then(|r| match s.rows.borrow().get(r)? {
            Row::Snippet(_, b) => Some(b.clone()),
            Row::Item(_) => None,
        });
        if let Some(b) = snippet {
            self.ui().preview(None, &[], false);
            return self.ui().show_text(&b);
        }
        let item = self.selected_item();
        let reps = item.as_ref().and_then(|i| s.store.reps(i.id).ok()).unwrap_or_default();
        let revealed = item.as_ref().is_some_and(|i| s.revealed.get() == Some(i.id));
        self.ui().preview(item.as_ref(), &reps, revealed);
    }

    fn move_by(&self, delta: isize) {
        let len = self.ivars().rows.borrow().len() as isize;
        if len > 0 {
            let at = self.selected_row().map_or(0, |r| r as isize + delta);
            self.select(at.clamp(0, len - 1) as usize);
        }
    }

    /// Handles a key in the history window. Returns false to let macOS handle it.
    pub(crate) fn key_down(&self, e: &NSEvent) -> bool {
        let ui = self.ui();
        // An input method that is composing text needs Return, Escape and the arrows.
        if let Some(editor) = ui.search.currentEditor().and_then(|e| e.downcast::<NSTextView>().ok())
            && NSTextInputClient::hasMarkedText(&*editor) {
                return false;
            }
        let flags = e.modifierFlags();
        let cmd = flags.contains(NSEventModifierFlags::Command);
        let shift = flags.contains(NSEventModifierFlags::Shift);
        let ctrl = flags.contains(NSEventModifierFlags::Control);
        let chars = e.charactersIgnoringModifiers().map(|c| c.to_string().to_lowercase()).unwrap_or_default();
        match e.keyCode() {
            125 => self.move_by(1),
            126 => self.move_by(-1),
            121 => self.move_by(10),
            116 => self.move_by(-10),
            53 => self.hide(),
            48 => self.command("mark"),
            36 | 76 if cmd => self.command("queue"),
            36 | 76 => self.paste(self.selected_row(), shift),
            51 if cmd && shift => self.command("clear"),
            51 if cmd => self.command("delete"),
            _ if ctrl && chars == "n" => self.move_by(1),
            _ if ctrl && chars == "p" => self.move_by(-1),
            _ if cmd => {
                let app = NSApplication::sharedApplication(self.mtm());
                let edit = |action: Sel| unsafe { app.sendAction_to_from(action, None, None) };
                match chars.as_str() {
                    "c" => self.command("copy"),
                    "p" => self.command("pin"),
                    "k" => self.show_actions(),
                    "r" => self.command("reveal"),
                    "o" => self.command("open"),
                    "," => self.command("settings"),
                    // An accessory app has no Edit menu to provide these.
                    "v" => drop(edit(sel!(paste:))),
                    "x" => drop(edit(sel!(cut:))),
                    "a" => drop(edit(sel!(selectAll:))),
                    d if d.len() == 1 && ("1"..="9").contains(&d) => {
                        let row = d.parse::<usize>().unwrap_or(1) - 1;
                        if row < self.ivars().rows.borrow().len() {
                            self.paste(Some(row), shift);
                        }
                    }
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    // ---- choosing items ----

    /// What Return does with the selected item.
    fn verb(&self) -> &'static str {
        if self.ivars().config.borrow().paste_automatically { "paste" } else { "copy" }
    }

    fn help(&self) -> String {
        format!("↩ {}   {KEYS}", self.verb())
    }

    /// Shows a check mark in the menu bar for a moment, because the window is gone.
    fn confirm_copy(&self) {
        if let Some(b) = self.ivars().status_item.get().and_then(|b| b.button(self.mtm())) {
            b.setImage(ui::symbol("checkmark", "Copied").as_deref());
            self.later(sel!(resetIcon:), 1.2);
        }
    }

    /// Puts an item on the clipboard without recording it again.
    fn put(&self, id: i64, plain: bool) -> Result<()> {
        let s = self.ivars();
        let pb = pasteboard::general();
        pasteboard::write(&pb, &s.store.get(id)?, &s.store.reps(id)?, plain)?;
        s.changes.set(pb.changeCount());
        s.store.touch(id)
    }

    fn put_text(&self, text: &str) -> Result<()> {
        let pb = pasteboard::general();
        pasteboard::write_text(&pb, text)?;
        self.ivars().changes.set(pb.changeCount());
        Ok(())
    }

    fn paste(&self, row: Option<usize>, plain: bool) {
        let s = self.ivars();
        let marked = s.marked.take();
        let snippet = row.and_then(|r| match s.rows.borrow().get(r)? {
            Row::Snippet(_, b) => Some(b.clone()),
            Row::Item(_) => None,
        });
        let done = if let Some(body) = snippet {
            let clip = if body.contains("{clipboard}") { pasteboard::text(&pasteboard::general()) } else { None };
            self.put_text(&transform::expand_snippet(&body, &clip.unwrap_or_default()))
        } else if !marked.is_empty() {
            let items: Vec<Item> = marked.iter().filter_map(|id| s.store.get(*id).ok()).collect();
            let text = items.iter().all(|i| !matches!(i.kind, Kind::Image | Kind::File) && !i.sensitive);
            if text {
                self.put_text(&items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join("\n"))
            } else if s.config.borrow().paste_automatically && keyboard::trusted(true) {
                self.hide();
                self.activate_target();
                s.queue.replace(items.iter().map(|i| i.id).collect());
                s.burst.set(true);
                return self.later(sel!(pasteNext:), 0.1);
            } else {
                s.marked.replace(marked);
                return self.report("Images, files and secrets cannot be combined. Press ⌘↩ to take them one at a time.");
            }
        } else if let Some(id) = self.id_at(row) {
            self.put(id, plain)
        } else {
            return;
        };
        match done {
            Ok(()) => {
                self.hide();
                self.press_paste();
            }
            Err(e) => self.report(&format!("{e:#}")),
        }
    }

    fn activate_target(&self) {
        if let Some(t) = self.ivars().target.borrow().as_ref().filter(|t| !t.isActive()) {
            t.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    }

    /// Sends Command-V to the app that was in front, once the window is gone.
    fn press_paste(&self) {
        if !self.ivars().config.borrow().paste_automatically {
            return self.confirm_copy();
        }
        // The first time, this shows the system's permission dialog. The item is
        // on the clipboard either way.
        if keyboard::trusted(true) {
            self.activate_target();
            self.later(sel!(sendPaste:), 0.1);
        }
    }

    fn paste_next(&self) {
        let s = self.ivars();
        let next = s.queue.borrow_mut().pop_front();
        let Some(id) = next else {
            s.burst.set(false);
            return;
        };
        let automatic = s.config.borrow().paste_automatically;
        match self.put(id, false) {
            Ok(()) if !automatic => {
                self.update_icon();
                return self.confirm_copy();
            }
            Ok(()) if keyboard::trusted(true) => self.later(sel!(sendPaste:), 0.05),
            Ok(()) => s.burst.set(false),
            Err(e) => {
                s.burst.set(false);
                self.report(&format!("{e:#}"));
            }
        }
        self.update_icon();
    }

    fn later(&self, action: Sel, delay: f64) {
        unsafe { self.performSelector_withObject_afterDelay(action, None, delay) };
    }

    // ---- commands ----

    fn command(&self, c: &str) {
        if let Err(e) = self.try_command(c) {
            self.report(&format!("{e:#}"));
        }
    }

    pub(crate) fn try_command(&self, c: &str) -> Result<()> {
        let s = self.ivars();
        let ui = self.ui();
        let (name, arg) = c.split_once(':').unwrap_or((c, ""));
        // Commands that need no item.
        match name {
            "show" => return Ok(self.show()),
            #[cfg(debug_assertions)]
            "capture" => {
                // Whichever of the two windows is open.
                let w: &NSWindow = if self.settings().visible() { self.settings().window() } else { &ui.panel };
                return Ok(capture(w, arg));
            }
            "settings" => {
                self.hide();
                return Ok(self.settings().show());
            }
            // From the command line, for the app that is in front.
            "paste" | "paste-plain" => {
                self.put(arg.parse()?, name == "paste-plain")?;
                s.target.replace(None);
                return Ok(self.press_paste());
            }
            "quit" => return Ok(NSApplication::sharedApplication(self.mtm()).terminate(None)),
            "pause" => {
                let until = arg.parse::<i64>().map_or(i64::MAX, |m| now() + m * 60_000);
                s.store.set_meta("paused_until", Some(&until.to_string()))?;
                return Ok(self.update_icon());
            }
            "resume" => {
                s.store.set_meta("paused_until", None)?;
                return Ok(self.update_icon());
            }
            "skip" => return Ok(s.skip_next.set(!s.skip_next.get())),
            "drop-queue" => {
                s.queue.borrow_mut().clear();
                return Ok(self.update_icon());
            }
            "login" => return login::set(!login::enabled()),
            "access" => {
                keyboard::trusted(true);
                return Ok(());
            }
            "config" | "scripts" => {
                let path = if name == "config" { config::config_path()? } else { config::scripts_dir()? };
                self.hide();
                std::process::Command::new("/usr/bin/open").arg(if name == "config" { "-t" } else { "-R" }).arg(path).spawn()?;
                return Ok(());
            }
            "clear" => {
                if self.ask("Clear the clipboard history?", "Pinned items and collections stay.", "Clear", None).is_some() {
                    Store::open_default()?.clear(false)?;
                    if ui.panel.isVisible() {
                        self.reload(None);
                    }
                }
                return Ok(());
            }
            "queue" => {
                let mut ids = s.marked.take();
                if !arg.is_empty() {
                    ids = arg.split(',').map(str::parse).collect::<Result<_, _>>()?;
                } else if ids.is_empty() {
                    ids.extend(self.selected_id());
                }
                if ids.is_empty() {
                    return Ok(());
                }
                s.burst.set(false);
                s.queue.replace(ids.into());
                self.hide();
                return Ok(self.update_icon());
            }
            _ => {}
        }
        let Some(item) = self.selected_item() else { return Ok(()) };
        let id = item.id;
        match name {
            "copy" => {
                self.put(id, false)?;
                self.hide();
                self.confirm_copy();
            }
            "pin" => {
                s.store.set_pinned(id, !item.pinned)?;
                self.reload(Some(id));
            }
            "delete" => {
                let row = self.selected_row().unwrap_or(0);
                Store::open_default()?.delete(id)?;
                s.marked.borrow_mut().retain(|m| *m != id);
                self.reload(None);
                let len = s.rows.borrow().len();
                if len > 0 {
                    self.select(row.min(len - 1));
                }
            }
            "reveal" => {
                s.revealed.set(if s.revealed.get() == Some(id) { None } else { Some(id) });
                self.preview();
            }
            "mark" => {
                {
                    let mut m = s.marked.borrow_mut();
                    match m.iter().position(|x| *x == id) {
                        Some(p) => drop(m.remove(p)),
                        None => m.push(id),
                    }
                }
                let row = self.selected_row().unwrap_or(0);
                ui.table.reloadData();
                self.select(row);
                self.move_by(1);
                let n = s.marked.borrow().len();
                ui.set_status(&if n == 0 { self.help() } else { format!("{n} marked   ↩ {} all   ⌘↩ take one at a time with the queue hotkey", self.verb()) });
            }
            "open" => match item.kind {
                Kind::Link => {
                    let url = NSURL::URLWithString(&NSString::from_str(item.text.trim())).context("this link is not valid")?;
                    self.hide();
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
                Kind::File => {
                    let path = item.text.lines().next().unwrap_or_default();
                    std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn()?;
                    self.hide();
                }
                _ => ui.set_status("Only links and files can be opened"),
            },
            "collect" => {
                s.store.set_collection(id, Some(arg).filter(|a| !a.is_empty()))?;
                self.reload(Some(id));
            }
            "new-collection" => {
                if let Some(n) = self.ask("New collection", "Items in a collection are never removed automatically.", "Add", Some("Name")) {
                    s.store.set_collection(id, Some(&n))?;
                    self.reload(Some(id));
                }
            }
            "snippet" => {
                if let Some(n) = self.ask("Save as snippet", "Type ; in the search field to find it. {date}, {time} and {clipboard} are filled in when you paste.", "Save", Some("Name")) {
                    Store::open_default()?.set_snippet(&n, crate::cli::content(&item))?;
                    ui.set_status("Saved. Type ; to see your snippets.");
                }
            }
            "transform" | "script" | "ai" => {
                let action = match name {
                    "transform" => Action::Transform(arg.into()),
                    "script" => Action::Script(arg.into()),
                    _ => Action::Ai(arg.into()),
                };
                ui.set_status("Working…");
                worker::act(id, action, s.config.borrow().clone(), s.sender.clone());
            }
            _ => {}
        }
        Ok(())
    }

    /// Shows a dialog, with a field if it has a name. Returns the typed text, or an empty string.
    fn ask(&self, title: &str, detail: &str, button: &str, field: Option<&str>) -> Option<String> {
        let s = self.ivars();
        let mtm = self.mtm();
        let ui = self.ui();
        let was_visible = ui.panel.isVisible();
        s.dialog.set(true);
        ui.panel.orderOut(None);
        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        let fields: Vec<_> = field.iter().map(|name| settings::Field::Line(name, "")).collect();
        let typed = settings::form(mtm, title, detail, button, &fields);
        if was_visible {
            ui.panel.makeKeyAndOrderFront(None);
        }
        s.dialog.set(false);
        let text = typed?.first().map(|t| t.trim().to_owned()).unwrap_or_default();
        (field.is_none() || !text.is_empty()).then_some(text)
    }

    // ---- menus ----

    fn add_to(&self, menu: &NSMenu, title: &str, command: &str) -> Retained<NSMenuItem> {
        let i = NSMenuItem::new(self.mtm());
        i.setTitle(&NSString::from_str(title));
        unsafe {
            i.setRepresentedObject(Some(&NSString::from_str(command)));
            i.setTarget(Some(self));
            i.setAction(Some(sel!(menuChosen:)));
        }
        menu.addItem(&i);
        i
    }

    fn submenu(&self, menu: &NSMenu, title: &str, entries: impl IntoIterator<Item = (String, String)>) {
        let sub = NSMenu::new(self.mtm());
        entries.into_iter().for_each(|(t, c)| drop(self.add_to(&sub, &t, &c)));
        if sub.numberOfItems() > 0 {
            let i = NSMenuItem::new(self.mtm());
            i.setTitle(&NSString::from_str(title));
            i.setSubmenu(Some(&sub));
            menu.addItem(&i);
        }
    }

    fn show_actions(&self) {
        let s = self.ivars();
        let Some(item) = self.selected_item() else { return };
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        match item.kind {
            Kind::Link => drop(self.add_to(&menu, "Open Link", "open")),
            Kind::File => drop(self.add_to(&menu, "Show in Finder", "open")),
            _ => {}
        }
        self.submenu(&menu, "Transform", transform::BUILT_IN.iter().map(|(id, l)| (l.to_string(), format!("transform:{id}"))));
        self.submenu(&menu, "Scripts", transform::scripts().unwrap_or_default().into_iter().map(|(n, _)| (n.clone(), format!("script:{n}"))));
        let c = s.config.borrow().clone();
        if c.ai.enabled && !item.sensitive {
            self.submenu(&menu, "AI (on this Mac)", c.ai.actions.iter().map(|a| (a.name.clone(), format!("ai:{}", a.name))));
        }
        let mut sets: Vec<_> = s.store.collections().unwrap_or_default().into_iter().map(|(n, _)| (n.clone(), format!("collect:{n}"))).collect();
        sets.push(("New Collection…".into(), "new-collection".into()));
        if item.collection.is_some() {
            sets.push(("Remove from Collection".into(), "collect".into()));
        }
        self.submenu(&menu, "Collection", sets);
        self.add_to(&menu, "Save as Snippet…", "snippet");
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        self.add_to(&menu, if item.pinned { "Unpin" } else { "Pin" }, "pin");
        self.add_to(&menu, "Delete", "delete");
        let table = &self.ui().table;
        let r = table.rectOfRow(table.selectedRow());
        menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(40.0, r.origin.y + r.size.height), Some(table));
    }

    fn fill_status_menu(&self, menu: &NSMenu) {
        let s = self.ivars();
        let mtm = self.mtm();
        let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.removeAllItems();
        self.add_to(menu, &format!("Show History ({})", settings::pretty(&s.config.borrow().hotkey)), "show");
        let queued = s.queue.borrow().len();
        if queued > 0 {
            self.add_to(menu, &format!("Empty Queue ({queued})"), "drop-queue");
        }
        line();
        if self.paused() {
            self.add_to(menu, "Resume Recording", "resume");
        } else {
            self.add_to(menu, "Pause for 1 Hour", "pause:60");
            self.add_to(menu, "Pause Until Resumed", "pause");
            let skip = self.add_to(menu, "Ignore Next Copy", "skip");
            skip.setState(if s.skip_next.get() { NSControlStateValueOn } else { NSControlStateValueOff });
        }
        self.add_to(menu, "Clear History…", "clear");
        line();
        if s.config.borrow().paste_automatically && !keyboard::trusted(false) {
            self.add_to(menu, "Allow Pasting (Accessibility)…", "access");
        }
        let at_login = self.add_to(menu, "Launch at Login", "login");
        at_login.setState(if login::enabled() { NSControlStateValueOn } else { NSControlStateValueOff });
        self.add_to(menu, "Settings…", "settings");
        self.add_to(menu, "Scripts Folder…", "scripts");
        line();
        self.add_to(menu, "Quit Pst", "quit");
    }

    fn update_icon(&self) {
        let s = self.ivars();
        let Some(bar) = s.status_item.get() else { return };
        let Some(button) = bar.button(self.mtm()) else { return };
        let queued = s.queue.borrow().len();
        let (name, text) = if self.paused() { ("pause.circle", "Pst, paused") } else { ("list.clipboard", "Pst") };
        button.setImage(ui::symbol(name, text).as_deref());
        button.setImagePosition(NSCellImagePosition::ImageLeft);
        button.setTitle(&NSString::from_str(&if queued > 0 { queued.to_string() } else { String::new() }));
        button.setToolTip(Some(&NSString::from_str(text)));
    }

    /// Shows a message in the window, or in the menu bar's tooltip while it is closed.
    fn report(&self, message: &str) {
        self.ui().set_status(message);
        eprintln!("pst: {message}");
        if let Some(b) = self.ivars().status_item.get().and_then(|b| b.button(self.mtm())) {
            b.setToolTip(Some(&NSString::from_str(message)));
        }
    }

    /// For screenshots: PST_POSE=light or dark, on a plain background that hides the desktop.
    #[cfg(debug_assertions)]
    fn pose(&self) {
        let Ok(look) = std::env::var("PST_POSE") else { return };
        let name = unsafe { if look == "light" { NSAppearanceNameAqua } else { NSAppearanceNameDarkAqua } };
        NSApplication::sharedApplication(self.mtm()).setAppearance(NSAppearance::appearanceNamed(name).as_deref());
        let view = self.ui().panel.contentView().unwrap();
        let back = NSBox::initWithFrame(NSBox::alloc(self.mtm()), view.bounds());
        back.setBoxType(NSBoxType::Custom);
        back.setBorderWidth(0.0);
        back.setFillColor(&NSColor::windowBackgroundColor());
        view.addSubview_positioned_relativeTo(&back, NSWindowOrderingMode::Below, None);
    }

    /// Draws the window into a PNG for development, without showing it.
    #[cfg(debug_assertions)]
    fn snapshot(&self, path: &str) {
        let ui = self.ui();
        if let Some(n) = std::env::var("PST_TAB").ok().and_then(|n| n.parse().ok()) {
            self.settings().select_tab(n);
            self.settings().simulate(&std::env::var("PST_STEPS").unwrap_or_default());
            let c = Config::load().unwrap();
            self.settings().show_models(&crate::ai::models(&c.ai.url).map_err(|e| format!("{e:#}")));
            return draw(&self.settings().window().contentView().unwrap(), path);
        }
        ui.search.setStringValue(&NSString::from_str(&std::env::var("PST_QUERY").unwrap_or_default()));
        self.reload(None);
        self.move_by(std::env::var("PST_ROW").ok().and_then(|r| r.parse().ok()).unwrap_or(0));
        ui.set_status(&self.help());
        // Keys as `code+modifiers`, for example `48,51c` for Tab and then Command-Delete.
        for k in std::env::var("PST_KEYS").unwrap_or_default().split(',').filter(|k| !k.is_empty()) {
            let digits = k.trim_end_matches(|c: char| c.is_alphabetic());
            let (mut flags, mut letter) = (NSEventModifierFlags::empty(), "");
            for (i, m) in k[digits.len()..].char_indices() {
                match m {
                    'c' if i == 0 => flags |= NSEventModifierFlags::Command,
                    's' if i == 0 => flags |= NSEventModifierFlags::Shift,
                    _ => letter = &k[digits.len() + i..],
                }
            }
            let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, 0, None,
                &NSString::from_str(letter), &NSString::from_str(letter), false, digits.parse().unwrap(),
            ).unwrap();
            eprintln!("key {k}: handled {}", self.key_down(&e));
        }
        draw(&ui.panel.contentView().unwrap(), path);
    }
}

/// Saves the window as macOS shows it. An app may capture its own windows without permission.
#[cfg(debug_assertions)]
fn capture(w: &NSWindow, path: &str) {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCreateImage(bounds: NSRect, list: u32, window: u32, options: u32) -> *mut AnyObject;
    }
    // CGRectNull means the window's own bounds; 8 is "including this window", 1 leaves out the shadow.
    let null = NSRect::new(NSPoint::new(f64::INFINITY, f64::INFINITY), NSSize::ZERO);
    unsafe {
        let image = CGWindowListCreateImage(null, 8, w.windowNumber() as u32, 1);
        assert!(!image.is_null(), "macOS gave no image");
        let rep: Retained<NSBitmapImageRep> = msg_send![<NSBitmapImageRep as objc2::AnyThread>::alloc(), initWithCGImage: image.cast::<CGImage>()];
        let png = rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()).unwrap();
        std::fs::write(path, png.to_vec()).unwrap();
    }
}

/// Only the type's name, for the call above.
#[cfg(debug_assertions)]
#[repr(C)]
struct CGImage([u8; 0]);

#[cfg(debug_assertions)]
unsafe impl objc2::RefEncode for CGImage {
    const ENCODING_REF: objc2::Encoding = objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGImage", &[]));
}

#[cfg(debug_assertions)]
fn draw(view: &NSView, path: &str) {
    view.layoutSubtreeIfNeeded();
    let rep = view.bitmapImageRepForCachingDisplayInRect(view.bounds()).unwrap();
    view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &rep);
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.unwrap();
    std::fs::write(path, png.to_vec()).unwrap();
    std::process::exit(0);
}
