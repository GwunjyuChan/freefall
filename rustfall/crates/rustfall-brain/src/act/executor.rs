//! Executor: runs validated commands as OS input (live) or records them
//! (dry-run) (`act/executor.py`).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::clock::SessionClock;
use crate::commands::{Command, ELEMENT_VERBS};
use crate::safety::killswitch::KillSwitch;
use crate::screen::ScreenFrame;

use super::events::{EventKind, HeldState, OSEvent, plan_events, release_all};
use super::mapping::Mapping;

pub const INPUT_VERBS: &[&str] = &[
    "move", "click", "double", "drag", "scroll", "type", "press", "hold", "release", "wait",
];

#[derive(Clone, Debug)]
pub struct ExecResult {
    pub command: Command,
    pub events: Vec<OSEvent>,
    /// Session time the last OS event was posted.
    pub posted_t: Option<f64>,
    /// A remote client's own clock when it posted the input (its ack's `at`),
    /// comparable with frames' `captured`; None for local input.
    pub posted_client_t: Option<f64>,
    pub injected: bool,
    pub error: Option<String>,
}

impl ExecResult {
    pub fn new(command: Command) -> Self {
        Self {
            command,
            events: vec![],
            posted_t: None,
            posted_client_t: None,
            injected: false,
            error: None,
        }
    }

    pub fn failed(command: Command, error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::new(command)
        }
    }
}

pub type ExecFuture<'a> = Pin<Box<dyn Future<Output = ExecResult> + Send + 'a>>;

/// Where the brain sends the lines it allowed: this process's executor, or a client.
pub trait CommandSink: Send + Sync {
    fn held(&self) -> HeldState;
    fn killswitch(&self) -> Arc<KillSwitch>;
    fn execute<'a>(&'a self, cmd: &'a Command, frame: Option<&'a ScreenFrame>) -> ExecFuture<'a>;
    /// Let go of every held key and button now.
    fn release_all(&self) -> Vec<OSEvent>;
}

/// Posts OS input events.
pub trait Backend: Send + Sync {
    fn name(&self) -> &str;
    fn post(&self, ev: &OSEvent) -> Result<(), String>;
}

/// Records events instead of posting them. Injects nothing.
#[derive(Default)]
pub struct DryRunBackend {
    pub posted: Mutex<Vec<OSEvent>>,
}

impl DryRunBackend {
    pub fn posted(&self) -> Vec<OSEvent> {
        self.posted.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Backend for DryRunBackend {
    fn name(&self) -> &str {
        "dry-run"
    }
    fn post(&self, ev: &OSEvent) -> Result<(), String> {
        self.posted.lock().unwrap_or_else(|e| e.into_inner()).push(ev.clone());
        Ok(())
    }
}

#[derive(Default)]
struct State {
    held: HeldState,
    /// Where the last posted pointer event went.
    pointer: Option<(f64, f64)>,
    /// Where the held mouse button went down: release_all lets go there.
    pressed_at: Option<(f64, f64)>,
}

pub struct Executor {
    pub backend: Arc<dyn Backend>,
    pub clock: SessionClock,
    pub killswitch: Arc<KillSwitch>,
    pub live: bool,
    /// Counts the user's own input events; typing stops when it changes.
    pub user_event_count: Option<Box<dyn Fn() -> u64 + Send + Sync>>,
    state: Mutex<State>,
}

impl Executor {
    pub fn new(backend: Arc<dyn Backend>, clock: SessionClock, killswitch: Arc<KillSwitch>, live: bool) -> Self {
        Self {
            backend,
            clock,
            killswitch,
            live,
            user_event_count: None,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn pointer(&self) -> Option<(f64, f64)> {
        self.state().pointer
    }

    async fn run(&self, cmd: &Command, frame: Option<&ScreenFrame>) -> ExecResult {
        let mut res = ExecResult::new(cmd.clone());
        let v = cmd.verb.as_str();
        if ELEMENT_VERBS.contains(&v) {
            // Only a client that sent the element table can act on its ids.
            res.error = Some("element commands need a client with an element table".into());
            return res;
        }
        if self.live && (v == "open" || v == "copy") {
            res.error = Some(format!("{v} needs the Freefall app client"));
            return res;
        }
        if !INPUT_VERBS.contains(&v) {
            res.posted_t = Some(self.clock.now());
            return res;
        }
        let mapping = frame.map(Mapping::for_frame);
        let mut held = self.state().held.clone();
        match plan_events(cmd, mapping.as_ref(), &mut held) {
            Ok(evs) => res.events = evs,
            Err(e) => {
                res.error = Some(e);
                return res;
            }
        }
        // Dropped mid-way (a cancel): let go of whatever went down.
        let guard = ReleaseOnDrop(self, true);
        self.post_events(&mut res).await;
        std::mem::forget(guard);
        if res.error.is_some() {
            self.release_all_now();
        }
        res.posted_t = Some(self.clock.now());
        res.injected = self.live && res.error.is_none();
        res
    }

    async fn post_events(&self, res: &mut ExecResult) {
        const STOPPED: &str = "stopped by kill switch";
        let count = if self.live && res.command.verb == "type" {
            self.user_event_count.as_ref()
        } else {
            None
        };
        let before = count.map(|c| c()).unwrap_or(0);
        let mut posted = 0;
        let mut prev: Option<EventKind> = None;
        for (index, ev) in res.events.clone().iter().enumerate() {
            if self.killswitch.stopped() {
                res.error = Some(STOPPED.into());
                break;
            }
            if ev.kind == EventKind::Sleep {
                tokio::time::sleep(Duration::from_millis(ev.ms.max(0) as u64)).await;
                continue;
            }
            if self.live && prev == Some(EventKind::MouseMove) && ev.kind == EventKind::MouseDown {
                tokio::time::sleep(Duration::from_millis(15)).await; // let the target see hover first
            }
            if self.killswitch.stopped() {
                res.error = Some(STOPPED.into());
                break;
            }
            if let Err(e) = self.backend.post(ev) {
                res.error = Some(format!("posting input failed: {e}"));
                break;
            }
            posted = index + 1;
            if self.live && ev.kind == EventKind::Unicode {
                // Let queued stops run before the next chunk or a following Enter.
                tokio::task::yield_now().await;
                if self.killswitch.stopped() {
                    res.error = Some(STOPPED.into());
                    break;
                }
                if count.is_some_and(|c| c() != before) {
                    res.error = Some("typing interrupted by user input".into());
                    break;
                }
            }
            let mut s = self.state();
            match ev.kind {
                EventKind::KeyDown => {
                    let k = ev.key.clone().unwrap_or_default();
                    if !s.held.keys.contains(&k) {
                        s.held.keys.push(k);
                    }
                }
                EventKind::KeyUp => {
                    let k = ev.key.clone().unwrap_or_default();
                    s.held.keys.retain(|h| *h != k);
                }
                EventKind::MouseDown => {
                    s.held.button = Some(ev.button.clone());
                    // `hold mouse` goes down where the last move left the pointer.
                    s.pressed_at = match (ev.x, ev.y) {
                        (Some(x), Some(y)) => Some((x, y)),
                        _ => s.pointer,
                    };
                }
                EventKind::MouseUp => {
                    s.held.button = None;
                    s.pressed_at = None;
                }
                _ => {}
            }
            if let (Some(x), Some(y)) = (ev.x, ev.y) {
                s.pointer = Some((x, y));
            }
            prev = Some(ev.kind);
        }
        if self.live && res.error.is_some() {
            // Report only the events that went out.
            res.events.truncate(posted);
        }
    }

    /// Let go of every held key and button. A held mouse button is dragged
    /// back to where it went down and let go there, since a button fires
    /// where it is released. Posts even after the kill switch: it only lets go.
    pub fn release_all_now(&self) -> Vec<OSEvent> {
        let evs = {
            let mut s = self.state();
            let back = if s.held.button.is_some() { s.pressed_at } else { None };
            s.pressed_at = None;
            let mut evs = release_all(&mut s.held);
            if let Some((x, y)) = back {
                let button = evs[0].button.clone();
                let mut moved = vec![OSEvent::at(EventKind::MouseDrag, x, y, 0).with_button(&button)];
                moved.extend(evs.into_iter().map(|e| {
                    if e.kind == EventKind::MouseUp {
                        OSEvent::at(EventKind::MouseUp, x, y, 0).with_button(&e.button)
                    } else {
                        e
                    }
                }));
                evs = moved;
                s.pointer = Some((x, y));
            }
            evs
        };
        for ev in &evs {
            let _ = self.backend.post(ev);
        }
        evs
    }
}

struct ReleaseOnDrop<'a>(&'a Executor, bool);

impl Drop for ReleaseOnDrop<'_> {
    fn drop(&mut self) {
        if self.1 {
            self.0.release_all_now();
        }
    }
}

impl CommandSink for Executor {
    fn held(&self) -> HeldState {
        self.state().held.clone()
    }
    fn killswitch(&self) -> Arc<KillSwitch> {
        self.killswitch.clone()
    }
    fn execute<'a>(&'a self, cmd: &'a Command, frame: Option<&'a ScreenFrame>) -> ExecFuture<'a> {
        Box::pin(self.run(cmd, frame))
    }
    fn release_all(&self) -> Vec<OSEvent> {
        self.release_all_now()
    }
}
