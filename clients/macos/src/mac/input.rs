//! CGEvent input, tagged with `EVENT_TAG` (kCGEventSourceUserData) so the
//! input tap and the arbiter ignore the agent's own events.
//!
//! Background mode posts to the bound app's process only (CGEventPostToPid):
//! the user's pointer does not move and no other app gets the events. Clicks
//! carry the target window's number (fields 91 and 92), because events
//! posted to a process skip the window server's hit test. Drive mode posts
//! to the HID event stream.

use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
    CGMouseButton, CGScrollEventUnit,
};

use freefall_client_core::backend::Input;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_client_core::safety::EVENT_TAG;

use super::sck;
use crate::events::{self, MouseKind, Op, PostState};
use crate::keys::Layout;
use crate::windows::{MacWindow, window_for_click};

/// kCGMouseEventWindowUnderMousePointer(ThatCanHandleThisEvent).
const WINDOW_UNDER_POINTER: CGEventField = CGEventField(91);
const WINDOW_THAT_CAN_HANDLE: CGEventField = CGEventField(92);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Dest {
    System,
    Process(u32),
}

pub struct MacInput {
    source: Option<CFRetained<CGEventSource>>,
    layout: Layout,
    state: PostState,
    held: Held,
    dest: Option<Dest>,
}

impl MacInput {
    pub fn new(layout: Layout) -> MacInput {
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        if let Some(s) = source.as_deref() {
            CGEventSource::set_user_data(Some(s), EVENT_TAG);
            // Let our events through right after real user input.
            CGEventSource::set_local_events_suppression_interval(Some(s), 0.0);
        }
        MacInput {
            source,
            layout,
            state: PostState::default(),
            held: Held::default(),
            dest: None,
        }
    }

    fn mouse_types(kind: MouseKind, b: Button) -> (CGEventType, CGMouseButton) {
        let (down, up, drag, cg) = match b {
            Button::Left => (
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseUp,
                CGEventType::LeftMouseDragged,
                CGMouseButton::Left,
            ),
            Button::Right => (
                CGEventType::RightMouseDown,
                CGEventType::RightMouseUp,
                CGEventType::RightMouseDragged,
                CGMouseButton::Right,
            ),
            Button::Middle => (
                CGEventType::OtherMouseDown,
                CGEventType::OtherMouseUp,
                CGEventType::OtherMouseDragged,
                CGMouseButton::Center,
            ),
        };
        let t = match kind {
            MouseKind::Move => CGEventType::MouseMoved,
            MouseKind::Down => down,
            MouseKind::Up => up,
            MouseKind::Drag => drag,
        };
        (t, cg)
    }

    fn deliver(event: &CGEvent, flags: u64, dest: Dest) {
        CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, EVENT_TAG);
        CGEvent::set_flags(Some(event), CGEventFlags(flags));
        match dest {
            Dest::System => CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event)),
            Dest::Process(pid) => CGEvent::post_to_pid(pid as i32, Some(event)),
        }
    }

    fn send(&self, op: &Op, dest: Dest, windows: &[MacWindow]) -> Result<(), String> {
        let src = self.source.as_deref();
        let failed = |what: &str| format!("input: could not create a {what} event");
        match op {
            Op::Sleep { ms } => std::thread::sleep(std::time::Duration::from_millis(*ms)),
            Op::Mouse {
                kind,
                button,
                x,
                y,
                click_state,
                flags,
            } => {
                let (t, b) = Self::mouse_types(*kind, *button);
                let ev =
                    CGEvent::new_mouse_event(src, t, CGPoint { x: *x, y: *y }, b).ok_or_else(|| failed("mouse"))?;
                if matches!(kind, MouseKind::Down | MouseKind::Up) {
                    CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventClickState, *click_state);
                }
                if let Dest::Process(pid) = dest
                    && let Some(wid) = window_for_click(windows, pid, *x, *y)
                {
                    CGEvent::set_integer_value_field(Some(&ev), WINDOW_UNDER_POINTER, wid as i64);
                    CGEvent::set_integer_value_field(Some(&ev), WINDOW_THAT_CAN_HANDLE, wid as i64);
                }
                Self::deliver(&ev, *flags, dest);
            }
            Op::Key { code, down, flags } => {
                let ev = CGEvent::new_keyboard_event(src, *code, *down).ok_or_else(|| failed("key"))?;
                Self::deliver(&ev, *flags, dest);
            }
            Op::Unicode { units, flags } => {
                for down in [true, false] {
                    let ev = CGEvent::new_keyboard_event(src, 0, down).ok_or_else(|| failed("text"))?;
                    // SAFETY: `units` holds `units.len()` UTF-16 code units.
                    unsafe { CGEvent::keyboard_set_unicode_string(Some(&ev), units.len() as _, units.as_ptr()) };
                    Self::deliver(&ev, *flags, dest);
                }
            }
            Op::Scroll { dx, dy, x, y, flags } => {
                let ev = CGEvent::new_scroll_wheel_event2(src, CGScrollEventUnit::Line, 2, *dy, *dx, 0)
                    .ok_or_else(|| failed("scroll"))?;
                CGEvent::set_location(Some(&ev), CGPoint { x: *x, y: *y });
                Self::deliver(&ev, *flags, dest);
            }
        }
        Ok(())
    }

    /// Post `events`, one at a time so `held` follows what went out. Every
    /// event is planned first: an unknown key refuses the whole batch.
    fn run(&mut self, events: &[PlannedEvent], dest: Dest) -> Result<(), String> {
        let mut check = self.state.clone();
        events::ops(events, &self.layout, &mut check)?;
        let clicks = events.iter().any(|e| {
            matches!(
                e,
                PlannedEvent::MouseDown { .. } | PlannedEvent::MouseUp { .. } | PlannedEvent::MouseMove { .. }
            )
        });
        let windows = match dest {
            Dest::Process(_) if clicks => {
                let content = sck::shareable()?;
                sck::mac_windows(&content)
            }
            _ => Vec::new(),
        };
        for e in events {
            let ops = events::ops(std::slice::from_ref(e), &self.layout, &mut self.state)?;
            for op in &ops {
                self.send(op, dest, &windows)?;
            }
            self.held.apply(e);
        }
        Ok(())
    }
}

impl Input for MacInput {
    fn name(&self) -> &'static str {
        "cgevent"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        let (dest, via) = match mode {
            Mode::Background => {
                let t = target.ok_or("bad_command: background mode needs a target app (--private NAME)")?;
                (Dest::Process(t.pid), "cgevent-pid")
            }
            Mode::Drive => (Dest::System, "cgevent"),
            Mode::DryRun | Mode::Guide => return Err("bad_command: this mode posts nothing".into()),
        };
        if self.dest.is_some_and(|d| d != dest) {
            self.release_all()?;
            self.state = PostState::default();
        }
        self.dest = Some(dest);
        match self.run(events, dest) {
            Ok(()) => Ok(via),
            Err(e) => {
                let _ = self.let_go();
                Err(e)
            }
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let names = self.held.names();
        if let Some(dest) = self.dest {
            let events = self.held.release_events();
            self.held.clear();
            self.run(&events, dest)?;
        }
        self.held.clear();
        Ok(names)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let names = self.held.names();
        if let Some(dest) = self.dest {
            let events = self.held.let_go_events();
            self.held.clear();
            self.run(&events, dest)?;
        }
        self.held.clear();
        Ok(names)
    }
}
