//! Global hot keys through Carbon's `RegisterEventHotKey`, as the Swift app
//! does: no permission needed, presses and releases both arrive, and the
//! key never reaches the app in front. Main thread only.

use std::cell::RefCell;
use std::ffi::c_void;

use crate::shortcut::Shortcut;

type EventRef = *mut c_void;
type EventHandlerCallRef = *mut c_void;
type EventTargetRef = *mut c_void;
type EventHotKeyRef = *mut c_void;
type EventHandlerRef = *mut c_void;
type Handler = unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventTargetRef;
    fn InstallEventHandler(
        target: EventTargetRef,
        handler: Handler,
        num_types: usize,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        out: *mut EventHandlerRef,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        mods: u32,
        id: EventHotKeyID,
        target: EventTargetRef,
        options: u32,
        out: *mut EventHotKeyRef,
    ) -> i32;
    fn UnregisterEventHotKey(key: EventHotKeyRef) -> i32;
    fn GetEventKind(event: EventRef) -> u32;
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        desired_type: u32,
        actual_type: *mut u32,
        size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> i32;
}

const fn code(b: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*b)
}

const CLASS_KEYBOARD: u32 = code(b"keyb");
const HOT_KEY_PRESSED: u32 = 5;
const HOT_KEY_RELEASED: u32 = 6;
const PARAM_DIRECT_OBJECT: u32 = code(b"----");
const TYPE_HOT_KEY_ID: u32 = code(b"hkid");
const SIGNATURE: u32 = code(b"FfRs");
const HOT_KEY_EXISTS: i32 = -9878;

/// Which hot key, and whether it went down.
pub type Callback = Box<dyn Fn(u32, bool)>;

thread_local! {
    static CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
}

unsafe extern "C" fn handler(_call: EventHandlerCallRef, event: EventRef, _data: *mut c_void) -> i32 {
    let mut id = EventHotKeyID { signature: 0, id: 0 };
    // SAFETY: Carbon passes a valid event; `id` is the size we say it is.
    let (status, kind) = unsafe {
        (
            GetEventParameter(
                event,
                PARAM_DIRECT_OBJECT,
                TYPE_HOT_KEY_ID,
                std::ptr::null_mut(),
                size_of::<EventHotKeyID>(),
                std::ptr::null_mut(),
                (&raw mut id).cast(),
            ),
            GetEventKind(event),
        )
    };
    if status == 0 && id.signature == SIGNATURE {
        let down = kind == HOT_KEY_PRESSED;
        CALLBACK.with(|c| {
            if let Some(cb) = c.borrow().as_ref() {
                cb(id.id, down);
            }
        });
    }
    0
}

/// Install the handler once. `cb(id, down)` runs on the main thread.
pub fn install(cb: Callback) -> Result<(), String> {
    CALLBACK.with(|c| *c.borrow_mut() = Some(cb));
    let specs = [
        EventTypeSpec {
            event_class: CLASS_KEYBOARD,
            event_kind: HOT_KEY_PRESSED,
        },
        EventTypeSpec {
            event_class: CLASS_KEYBOARD,
            event_kind: HOT_KEY_RELEASED,
        },
    ];
    let mut out: EventHandlerRef = std::ptr::null_mut();
    // SAFETY: the specs outlive the call (Carbon copies them); the handler is 'static.
    let status = unsafe {
        InstallEventHandler(
            GetApplicationEventTarget(),
            handler,
            specs.len(),
            specs.as_ptr(),
            std::ptr::null_mut(),
            &mut out,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("InstallEventHandler failed ({status})"))
    }
}

/// One registered hot key; unregistered on drop.
pub struct HotKey {
    key: EventHotKeyRef,
    pub shortcut: Shortcut,
}

impl Drop for HotKey {
    fn drop(&mut self) {
        // SAFETY: the reference came from RegisterEventHotKey.
        unsafe { UnregisterEventHotKey(self.key) };
    }
}

/// Register `s` as hot key `id`. Err(true) when another app holds it.
pub fn register(id: u32, s: Shortcut) -> Result<HotKey, bool> {
    let mut key: EventHotKeyRef = std::ptr::null_mut();
    // SAFETY: plain values and an out pointer.
    let status = unsafe {
        RegisterEventHotKey(
            u32::from(s.key),
            s.carbon_mods(),
            EventHotKeyID {
                signature: SIGNATURE,
                id,
            },
            GetApplicationEventTarget(),
            0,
            &mut key,
        )
    };
    match status {
        0 => Ok(HotKey { key, shortcut: s }),
        HOT_KEY_EXISTS => Err(true),
        _ => Err(false),
    }
}
