//! Builds the history window. Behavior lives in mod.rs.
use super::{Delegate, highlight};
use crate::{detect, search, store::{Item, Kind, PNG}};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::{AnyObject, ProtocolObject}, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

pub const W: f64 = 780.0;
pub const H: f64 = 480.0;
const LIST: f64 = 340.0;
const TOP: f64 = 56.0;
const BOTTOM: f64 = 28.0;
pub const ROW: f64 = 34.0;

define_class!(
    // SAFETY: NSPanel may be subclassed, and this class does not implement Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "PstPanel"]
    pub struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        // Comes before the Edit menu, so that Command-C copies the item and not the search text.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
            command && super::with_app(|a| a.key_down(event)).unwrap_or(false) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if event.r#type() == NSEventType::KeyDown && super::with_app(|a| a.key_down(event)).unwrap_or(false) {
                return;
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }
    }
);

pub struct Ui {
    pub panel: Retained<Panel>,
    pub search: Retained<NSTextField>,
    pub table: Retained<NSTableView>,
    pub text: Retained<NSTextView>,
    pub text_scroll: Retained<NSScrollView>,
    pub image: Retained<NSImageView>,
    pub info: Retained<NSTextField>,
    pub status: Retained<NSTextField>,
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn label(mtm: MainThreadMarker, frame: NSRect, size: f64) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(ns_string!(""), mtm);
    l.setFrame(frame);
    l.setFont(Some(&NSFont::systemFontOfSize(size)));
    l.setTextColor(Some(&NSColor::secondaryLabelColor()));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l
}

pub fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), Some(&NSString::from_str(description)))
}

pub fn build(mtm: MainThreadMarker, app: &Delegate) -> Ui {
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<Panel> = unsafe {
        msg_send![Panel::alloc(mtm), initWithContentRect: rect(0.0, 0.0, W, H), styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
    };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(ns_string!("Pst"));
    panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    panel.setTitlebarAppearsTransparent(true);
    panel.setMovableByWindowBackground(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Transient,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(app)));

    let back = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect(0.0, 0.0, W, H));
    back.setMaterial(NSVisualEffectMaterial::Popover);
    back.setState(NSVisualEffectState::Active);
    panel.setContentView(Some(&back));

    let search = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(18.0, H - 44.0, W - 36.0, 30.0));
    search.setBordered(false);
    search.setDrawsBackground(false);
    search.setFocusRingType(NSFocusRingType::None);
    search.setFont(Some(&NSFont::systemFontOfSize(21.0)));
    search.setPlaceholderString(Some(ns_string!("Search clipboard history")));
    search.setAccessibilityLabel(Some(ns_string!("Search clipboard history")));
    unsafe { search.setDelegate(Some(ProtocolObject::from_ref(app))) };
    back.addSubview(&search);

    let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), rect(0.0, 0.0, LIST, H - TOP - BOTTOM));
    let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("item"));
    column.setWidth(LIST - 34.0);
    table.addTableColumn(&column);
    table.setHeaderView(None);
    table.setRowHeight(ROW);
    table.setBackgroundColor(&NSColor::clearColor());
    table.setAccessibilityLabel(Some(ns_string!("Clipboard history")));
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(app)));
        table.setDelegate(Some(ProtocolObject::from_ref(app)));
        table.setTarget(Some(app));
        table.setDoubleAction(Some(sel!(rowDoubleClicked:)));
    }
    let list = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0.0, BOTTOM, LIST, H - TOP - BOTTOM));
    list.setDocumentView(Some(&table));
    list.setHasVerticalScroller(true);
    list.setDrawsBackground(false);
    back.addSubview(&list);

    let right = rect(LIST + 12.0, BOTTOM + 30.0, W - LIST - 24.0, H - TOP - BOTTOM - 34.0);
    let text_scroll = NSTextView::scrollableTextView(mtm);
    text_scroll.setFrame(right);
    text_scroll.setDrawsBackground(false);
    let text = text_scroll.documentView().and_then(|d| d.downcast::<NSTextView>().ok()).expect("a text view");
    text.setEditable(false);
    text.setDrawsBackground(false);
    text.setAccessibilityLabel(Some(ns_string!("Preview")));
    back.addSubview(&text_scroll);
    let image = NSImageView::initWithFrame(NSImageView::alloc(mtm), right);
    image.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    image.setHidden(true);
    back.addSubview(&image);

    let info = label(mtm, rect(LIST + 16.0, BOTTOM + 6.0, W - LIST - 32.0, 18.0), 11.0);
    back.addSubview(&info);
    let status = label(mtm, rect(16.0, 6.0, W - 32.0, 17.0), 11.0);
    back.addSubview(&status);
    for (x, y, w, h) in [(0.0, H - TOP, W, 1.0), (0.0, BOTTOM, W, 1.0), (LIST, BOTTOM, 1.0, H - TOP - BOTTOM)] {
        let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(x, y, w, h));
        line.setBoxType(NSBoxType::Separator);
        back.addSubview(&line);
    }
    panel.setInitialFirstResponder(Some(&search));
    Ui { panel, search, table, text, text_scroll, image, info, status }
}

fn icon(i: &Item) -> (&'static str, &'static str) {
    if i.sensitive {
        return ("lock", "Secret");
    }
    match i.kind {
        Kind::Text => ("text.alignleft", "Text"),
        Kind::Link => ("link", "Link"),
        Kind::Color => ("paintpalette", "Color"),
        Kind::Image => ("photo", "Image"),
        Kind::File => ("doc", "File"),
    }
}

pub struct RowInfo<'a> {
    pub title: String,
    pub item: Option<&'a Item>,
    pub marked: Option<usize>,
    pub index: usize,
}

pub fn row(mtm: MainThreadMarker, r: RowInfo) -> Retained<NSView> {
    let w = LIST - 34.0;
    let cell = NSTableCellView::initWithFrame(NSTableCellView::alloc(mtm), rect(0.0, 0.0, w, ROW));
    let (name, description) = r.item.map_or(("text.badge.plus", "Snippet"), icon);
    let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(4.0, 8.0, 18.0, 18.0));
    view.setImage(symbol(name, description).as_deref());
    if let Some((red, g, b)) = r.item.filter(|i| i.kind == Kind::Color && !i.sensitive).and_then(|i| detect::color(&i.text)) {
        view.setImage(symbol("circle.fill", "Color").as_deref());
        view.setContentTintColor(Some(&color(red, g, b)));
    }
    let title = label(mtm, rect(28.0, 8.0, w - 72.0, 18.0), 13.0);
    title.setTextColor(Some(&NSColor::labelColor()));
    title.setStringValue(&NSString::from_str(&r.title));
    let hint = label(mtm, rect(w - 42.0, 9.0, 42.0, 16.0), 11.0);
    hint.setAlignment(NSTextAlignment::Right);
    let mut h = String::new();
    if let Some(m) = r.marked {
        h = format!("✓{m}");
    } else if r.index < 9 {
        h = format!("⌘{}", r.index + 1);
    }
    if r.item.is_some_and(|i| i.pinned) {
        h.insert_str(0, "📌 ");
    }
    hint.setStringValue(&NSString::from_str(&h));
    for v in [&*view as &NSView, &title, &hint] {
        cell.addSubview(v);
    }
    unsafe {
        cell.setTextField(Some(&title));
        cell.setImageView(Some(&view));
    }
    cell.into_super()
}

fn color(r: u8, g: u8, b: u8) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 1.0)
}

fn styled(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSMutableAttributedString> {
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let attrs = NSDictionary::from_slices(&keys, &[font as &AnyObject, color as &AnyObject]);
    unsafe { NSMutableAttributedString::initWithString_attributes(NSMutableAttributedString::alloc(), &NSString::from_str(text), Some(&attrs)) }
}

impl Ui {
    pub fn set_status(&self, s: &str) {
        self.status.setStringValue(&NSString::from_str(s));
    }

    pub fn show_text(&self, text: &str) {
        // Laying out a very long text would freeze the window.
        let short: String = text.chars().take(20_000).collect();
        let code = short.len() < 10_000 && detect::looks_like_code(&short);
        let font = if code { NSFont::monospacedSystemFontOfSize_weight(12.0, 0.0) } else { NSFont::systemFontOfSize(13.0) };
        let s = styled(&short, &font, &NSColor::labelColor());
        if code {
            for (start, len, style) in highlight::spans(&short) {
                let c = match style {
                    highlight::Style::Comment => NSColor::secondaryLabelColor(),
                    highlight::Style::Text => NSColor::systemRedColor(),
                    highlight::Style::Number => NSColor::systemBlueColor(),
                    highlight::Style::Keyword => NSColor::systemPurpleColor(),
                };
                unsafe { s.addAttribute_value_range(NSForegroundColorAttributeName, &c, NSRange::new(start, len)) };
            }
        }
        self.set_text(&s);
    }

    fn set_text(&self, s: &NSAttributedString) {
        self.image.setHidden(true);
        self.text_scroll.setHidden(false);
        if let Some(storage) = unsafe { self.text.textStorage() } {
            storage.setAttributedString(s);
        }
        self.text.scrollRangeToVisible(NSRange::new(0, 0));
    }

    pub fn preview(&self, i: Option<&Item>, reps: &[(String, Vec<u8>)], revealed: bool) {
        let Some(i) = i else {
            self.show_text("");
            return self.info.setStringValue(ns_string!(""));
        };
        let png = reps.iter().find(|r| r.0 == PNG);
        if i.sensitive && !revealed {
            self.show_text("This looks like a secret, so it is hidden.\n\nPress ⌘R to show it.");
        } else if let Some(img) = png.and_then(|p| crate::mac::pasteboard::image_from(&p.1)) {
            self.text_scroll.setHidden(true);
            self.image.setHidden(false);
            self.image.setImage(Some(&img));
        } else if let Some((r, g, b)) = detect::color(&i.text).filter(|_| i.kind == Kind::Color) {
            let s = styled("■\n", &NSFont::systemFontOfSize(110.0), &color(r, g, b));
            s.appendAttributedString(&styled(
                &format!("\n#{r:02X}{g:02X}{b:02X}\nrgb({r}, {g}, {b})"),
                &NSFont::monospacedSystemFontOfSize_weight(13.0, 0.0),
                &NSColor::labelColor(),
            ));
            self.set_text(&s);
        } else {
            self.show_text(&i.text);
        }
        let mut parts = vec![];
        parts.extend(i.app_name.clone());
        if let Some(t) = chrono::DateTime::from_timestamp_millis(i.used) {
            parts.push(t.with_timezone(&chrono::Local).format("%b %-d, %H:%M").to_string());
        }
        if !matches!(i.kind, Kind::Image | Kind::File) && !i.sensitive {
            parts.push(format!("{} characters", i.text.chars().count()));
        }
        if i.kind == Kind::Image {
            parts.push(i.text.clone());
        } else if !reps.is_empty() {
            parts.push("formatted".into());
        }
        if i.copies > 1 {
            parts.push(format!("copied {} times", i.copies));
        }
        parts.extend(i.collection.as_ref().map(|c| format!("in {c}")));
        self.info.setStringValue(&NSString::from_str(&parts.join("  ·  ")));
    }
}

pub fn title(i: &Item) -> String {
    search::title(i, 80)
}
