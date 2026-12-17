//! A listen-only CGEventTap on its own thread: every key, button, scroll and
//! pointer move reaches the session through the monitor channel. It never
//! modifies or blocks an event. Needs Accessibility or Input Monitoring.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};

use crate::monitor::{Signal, cg, from_cg};

struct Ctx {
    tx: Sender<Signal>,
    start: Instant,
    port: Cell<Option<NonNull<CFMachPort>>>,
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: NonNull<CGEvent>,
    user_info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `user_info` is the leaked Ctx of this tap; the event is valid for the call.
    let (ctx, ev) = unsafe { (&*(user_info as *const Ctx), event.as_ref()) };
    if event_type.0 == cg::TAP_DISABLED_BY_TIMEOUT || event_type.0 == cg::TAP_DISABLED_BY_USER_INPUT {
        if let Some(port) = ctx.port.get() {
            // SAFETY: the port lives as long as the tap thread.
            CGEvent::tap_enable(unsafe { port.as_ref() }, true);
        }
    } else {
        let keycode = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode);
        let user_data = CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData);
        if let Some(u) = from_cg(event_type.0, keycode, user_data, ctx.start.elapsed().as_secs_f64()) {
            let _ = ctx.tx.send(Signal::User(u));
        }
    }
    event.as_ptr()
}

/// Start the tap. Err when the system refuses it (no permission); the
/// session then has no way to be stopped, and acting modes are refused.
pub fn start(tx: Sender<Signal>) -> Result<(), String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("freefall-input-tap".into())
        .spawn(move || {
            let ctx: &'static Ctx = Box::leak(Box::new(Ctx {
                tx,
                start: Instant::now(),
                port: Cell::new(None),
            }));
            // SAFETY: the callback matches CGEventTapCallBack; `ctx` lives forever.
            let port: Option<CFRetained<CFMachPort>> = unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::SessionEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::ListenOnly,
                    cg::mask(),
                    Some(callback),
                    ctx as *const Ctx as *mut c_void,
                )
            };
            let Some(port) = port else {
                let _ = ready_tx.send(Err(
                    "cannot create the input tap (grant Accessibility or Input Monitoring)".to_string(),
                ));
                return;
            };
            ctx.port.set(Some(NonNull::from(&*port)));
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
                let _ = ready_tx.send(Err("cannot add the input tap to a run loop".to_string()));
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                let _ = ready_tx.send(Err("no run loop for the input tap".to_string()));
                return;
            };
            // SAFETY: reading an immutable framework constant.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            CGEvent::tap_enable(&port, true);
            let _ = ready_tx.send(Ok(()));
            CFRunLoop::run();
            // The run loop ended: dropping `tx` (leaked with ctx) is not
            // possible, so report the loss as a stop.
            let _ = ctx.tx.send(Signal::Stop);
        })
        .map_err(|e| format!("input tap thread: {e}"))?;
    ready_rx.recv().map_err(|_| "the input tap thread ended".to_string())?
}
