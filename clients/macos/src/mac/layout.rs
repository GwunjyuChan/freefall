//! The user's keyboard layout from Text Input Sources (Carbon) and
//! UCKeyTranslate, as the Swift client reads it. TIS asserts it runs on the
//! main thread, so the table is built once at start-up, before the session.

use std::ffi::c_void;

use crate::keys::Layout;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        actual_length: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFRelease(cf: *const c_void);
}

/// shiftKey and optionKey (Events.h) shifted down 8 bits, as UCKeyTranslate wants.
const SHIFT: u32 = 0x02;
const OPTION: u32 = 0x08;
const NO_DEAD_KEYS: u32 = 1;

fn table(source: *mut c_void) -> Layout {
    if source.is_null() {
        return Layout::default();
    }
    // SAFETY: TIS calls on a live input source on the main thread; the layout
    // data stays valid while `source` is retained (released below).
    unsafe {
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        let layout = if data.is_null() {
            Layout::default()
        } else {
            let bytes = CFDataGetBytePtr(data) as *const c_void;
            let kbd = LMGetKbdType() as u32;
            Layout::build(&|code, layer| {
                let mods = match layer {
                    1 => SHIFT,
                    2 => OPTION,
                    3 => SHIFT | OPTION,
                    _ => 0,
                };
                let mut dead = 0u32;
                let mut len = 0usize;
                let mut chars = [0u16; 4];
                let err = UCKeyTranslate(
                    bytes,
                    code,
                    0,
                    mods,
                    kbd,
                    NO_DEAD_KEYS,
                    &mut dead,
                    chars.len(),
                    &mut len,
                    chars.as_mut_ptr(),
                );
                (err == 0 && len == 1).then(|| String::from_utf16_lossy(&chars[..1]))
            })
        };
        CFRelease(source);
        layout
    }
}

/// The current layout, with an ASCII-capable layout filling the keys it
/// lacks (so `cmd+c` resolves under a Cyrillic layout).
pub fn current() -> Layout {
    // SAFETY: TIS copy functions return +1 references (or null), released in `table`.
    let (main, ascii) = unsafe {
        (
            TISCopyCurrentKeyboardLayoutInputSource(),
            TISCopyCurrentASCIICapableKeyboardLayoutInputSource(),
        )
    };
    table(main).merged(&table(ascii))
}
