//! Sends Command-V to the active app. This needs the Accessibility permission.
use anyhow::{Result, bail};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use std::ffi::c_void;

type Ref = *mut c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn CGEventSourceCreate(state: i32) -> Ref;
    fn CGEventCreateKeyboardEvent(source: Ref, key: u16, down: bool) -> Ref;
    fn CGEventSetFlags(event: Ref, flags: u64);
    fn CGEventPost(tap: u32, event: Ref);
    fn CFRelease(r: Ref);
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: Ref;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> Ref;
    fn TISGetInputSourceProperty(source: Ref, key: Ref) -> Ref;
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn LMGetKbdType() -> u8;
    #[allow(clippy::too_many_arguments)]
    fn UCKeyTranslate(
        layout: *const u8, key: u16, action: u16, modifiers: u32, keyboard: u32, options: u32,
        dead: *mut u32, max: usize, len: *mut usize, out: *mut u16,
    ) -> i32;
}

const COMMAND: u64 = 1 << 20;

/// Whether Pst may send keys. With `ask`, macOS shows its permission dialog.
pub fn trusted(ask: bool) -> bool {
    let key = NSString::from_str("AXTrustedCheckOptionPrompt");
    let opts = NSDictionary::from_slices(&[&*key], &[&*NSNumber::new_bool(ask)]);
    unsafe { AXIsProcessTrustedWithOptions((&*opts as *const NSDictionary<_, _>).cast()) }
}

/// The key that types "v". It differs between layouts such as QWERTY and Dvorak.
/// Call on the main thread only.
pub fn v_key() -> u16 {
    const QWERTY_V: u16 = 9;
    unsafe {
        let source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
        if source.is_null() {
            return QWERTY_V;
        }
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        let mut found = QWERTY_V;
        if !data.is_null() {
            let layout = CFDataGetBytePtr(data);
            for key in 0..64u16 {
                let (mut dead, mut len, mut out) = (0, 0, [0u16; 4]);
                // Modifier 1 is Command: some layouts switch to QWERTY while it is held.
                let e = UCKeyTranslate(layout, key, 3, 1, LMGetKbdType() as u32, 1, &mut dead, 4, &mut len, out.as_mut_ptr());
                if e == 0 && len == 1 && out[0] == b'v' as u16 {
                    found = key;
                    break;
                }
            }
        }
        CFRelease(source);
        found
    }
}

pub fn send_paste() -> Result<()> {
    if !trusted(false) {
        bail!("Pst needs the Accessibility permission to paste");
    }
    let key = v_key();
    unsafe {
        let source = CGEventSourceCreate(-1);
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(source, key, down);
            if e.is_null() {
                bail!("cannot create a key event");
            }
            // Set explicitly, so that keys still held from the hotkey don't count.
            CGEventSetFlags(e, COMMAND);
            CGEventPost(0, e);
            CFRelease(e);
        }
        if !source.is_null() {
            CFRelease(source);
        }
    }
    Ok(())
}
