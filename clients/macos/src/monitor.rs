//! The user's input, watched without consuming it, for the core runner's
//! `RunHooks.user_events`.
//!
//! A listen-only CGEventTap (`mac::tap`) sees every key, button, scroll and
//! pointer move. Events the agent posts carry `EVENT_TAG` in
//! kCGEventSourceUserData, so the arbiter ignores them. The tap runs on its
//! own thread and sends here through a channel.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Instant;

use freefall_client_core::safety::{UserEvent, UserEventKind};

use crate::keys::ESCAPE;

/// CGEventType raw values.
pub mod cg {
    pub const LEFT_MOUSE_DOWN: u32 = 1;
    pub const LEFT_MOUSE_UP: u32 = 2;
    pub const RIGHT_MOUSE_DOWN: u32 = 3;
    pub const RIGHT_MOUSE_UP: u32 = 4;
    pub const MOUSE_MOVED: u32 = 5;
    pub const LEFT_MOUSE_DRAGGED: u32 = 6;
    pub const RIGHT_MOUSE_DRAGGED: u32 = 7;
    pub const KEY_DOWN: u32 = 10;
    pub const KEY_UP: u32 = 11;
    pub const FLAGS_CHANGED: u32 = 12;
    pub const SCROLL_WHEEL: u32 = 22;
    pub const OTHER_MOUSE_DOWN: u32 = 25;
    pub const OTHER_MOUSE_UP: u32 = 26;
    pub const OTHER_MOUSE_DRAGGED: u32 = 27;
    pub const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    pub const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

    /// The events the tap listens to.
    pub const LISTEN: [u32; 14] = [
        KEY_DOWN,
        KEY_UP,
        FLAGS_CHANGED,
        LEFT_MOUSE_DOWN,
        RIGHT_MOUSE_DOWN,
        OTHER_MOUSE_DOWN,
        LEFT_MOUSE_UP,
        RIGHT_MOUSE_UP,
        OTHER_MOUSE_UP,
        MOUSE_MOVED,
        LEFT_MOUSE_DRAGGED,
        RIGHT_MOUSE_DRAGGED,
        OTHER_MOUSE_DRAGGED,
        SCROLL_WHEEL,
    ];

    pub fn mask() -> u64 {
        LISTEN.iter().fold(0, |m, t| m | (1u64 << t))
    }
}

/// One tapped event to a user event. `keycode` is kCGKeyboardEventKeycode,
/// `user_data` kCGEventSourceUserData (`EVENT_TAG` on the agent's own).
/// A modifier press or release (flagsChanged) counts as a key press: the
/// user is at the keyboard.
pub fn from_cg(event_type: u32, keycode: i64, user_data: i64, t: f64) -> Option<UserEvent> {
    let kind = match event_type {
        cg::KEY_DOWN => UserEventKind::KeyDown {
            escape: keycode == ESCAPE as i64,
        },
        cg::FLAGS_CHANGED => UserEventKind::KeyDown { escape: false },
        cg::KEY_UP => UserEventKind::KeyUp,
        cg::LEFT_MOUSE_DOWN | cg::RIGHT_MOUSE_DOWN | cg::OTHER_MOUSE_DOWN => UserEventKind::MouseDown,
        cg::LEFT_MOUSE_UP | cg::RIGHT_MOUSE_UP | cg::OTHER_MOUSE_UP => UserEventKind::MouseUp,
        cg::MOUSE_MOVED | cg::LEFT_MOUSE_DRAGGED | cg::RIGHT_MOUSE_DRAGGED | cg::OTHER_MOUSE_DRAGGED => {
            UserEventKind::MouseMove
        }
        cg::SCROLL_WHEEL => UserEventKind::Scroll,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: user_data,
        t,
    })
}

/// What the OS side sends to the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Signal {
    /// A key, button or pointer event: Esc twice and user takeover are the
    /// core arbiter's call.
    User(UserEvent),
    /// Stop everything at once (the tap was lost and could not come back).
    Stop,
}

/// Two Escape presses at the same instant: the core arbiter's "Esc twice".
pub fn stop_events(t: f64) -> [UserEvent; 2] {
    let esc = UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    [esc, esc]
}

/// The session's end of the tap thread. A thread that dies is reported as a
/// stop: the user would otherwise have no way to stop the agent.
#[derive(Debug)]
pub struct ChannelMonitor {
    rx: Receiver<Signal>,
    start: Instant,
    dead: bool,
    /// `idle()` keeps its own sender, so the channel never disconnects.
    _keep: Option<Sender<Signal>>,
}

impl ChannelMonitor {
    pub fn new() -> (ChannelMonitor, Sender<Signal>) {
        let (tx, rx) = channel();
        (
            ChannelMonitor {
                rx,
                start: Instant::now(),
                dead: false,
                _keep: None,
            },
            tx,
        )
    }

    /// A monitor with no OS side, for modes that post nothing (dry-run,
    /// Guide) when the tap could not start: it never reports a stop.
    pub fn idle() -> ChannelMonitor {
        let (tx, rx) = channel();
        ChannelMonitor {
            rx,
            start: Instant::now(),
            dead: false,
            _keep: Some(tx),
        }
    }

    /// Events since the last call. Never blocks.
    pub fn drain(&mut self) -> Vec<UserEvent> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(Signal::User(e)) => out.push(e),
                Ok(Signal::Stop) => out.extend(stop_events(self.start.elapsed().as_secs_f64())),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.dead {
                        self.dead = true;
                        out.extend(stop_events(self.start.elapsed().as_secs_f64()));
                    }
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::safety::{Decision, EVENT_TAG, InputArbiter};

    #[test]
    fn tapped_events_map_and_ours_keep_the_tag() {
        let esc = from_cg(cg::KEY_DOWN, 53, 0, 1.0).unwrap();
        assert_eq!(esc.kind, UserEventKind::KeyDown { escape: true });
        assert_eq!(
            from_cg(cg::KEY_DOWN, 0, 0, 1.0).unwrap().kind,
            UserEventKind::KeyDown { escape: false }
        );
        assert_eq!(
            from_cg(cg::FLAGS_CHANGED, 56, 0, 1.0).unwrap().kind,
            UserEventKind::KeyDown { escape: false }
        );
        assert_eq!(
            from_cg(cg::OTHER_MOUSE_DOWN, 0, 0, 1.0).unwrap().kind,
            UserEventKind::MouseDown
        );
        assert_eq!(
            from_cg(cg::LEFT_MOUSE_DRAGGED, 0, 0, 1.0).unwrap().kind,
            UserEventKind::MouseMove
        );
        assert_eq!(
            from_cg(cg::SCROLL_WHEEL, 0, 0, 1.0).unwrap().kind,
            UserEventKind::Scroll
        );
        assert_eq!(from_cg(cg::TAP_DISABLED_BY_TIMEOUT, 0, 0, 1.0), None);
        let ours = from_cg(cg::KEY_DOWN, 53, EVENT_TAG, 1.0).unwrap();
        let mut a = InputArbiter::new();
        assert_eq!(a.observe(ours, true), Decision::Ignore);
        assert_eq!(
            a.observe(ours, true),
            Decision::Ignore,
            "the agent's Esc never stops it"
        );
        assert_eq!(cg::mask() & (1 << cg::KEY_DOWN), 1 << cg::KEY_DOWN);
        assert_eq!(cg::mask() & (1 << 13), 0, "null events are not tapped");
    }

    #[test]
    fn a_stop_or_a_dead_tap_is_esc_twice() {
        let kills = |ev: &[UserEvent]| {
            let mut a = InputArbiter::new();
            ev.iter().any(|e| a.observe(*e, true) == Decision::KillAll)
        };
        let (mut m, tx) = ChannelMonitor::new();
        let key = from_cg(cg::KEY_DOWN, 0, 0, 0.1).unwrap();
        tx.send(Signal::User(key)).unwrap();
        assert_eq!(m.drain(), vec![key]);
        tx.send(Signal::Stop).unwrap();
        assert!(kills(&m.drain()));
        drop(tx);
        assert!(kills(&m.drain()), "a dead tap stops everything");
        assert!(m.drain().is_empty(), "reported once");
        let mut idle = ChannelMonitor::idle();
        assert!(idle.drain().is_empty());
    }
}
