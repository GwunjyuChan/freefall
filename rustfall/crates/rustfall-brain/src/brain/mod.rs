//! The planner loop (`brain/loop.py`).
//!
//! Per turn: take the newest frame, build the context, stream the model,
//! parse each complete line and queue it while the model keeps writing. A
//! single dispatcher runs safety gate -> executor in order. After the stream
//! ends, wait for the screen to react, then start the next turn with the
//! newest frame, held keys and confirmed commands.
//!
//! Not here yet: per-app notes and grounding "this/that" on the element
//! under the cursor.

mod dispatch;
mod point;
mod replay;
mod run;
mod turn;
mod wire;

pub use wire::{MAX_RECOVERIES, RECOVERY_HINTS, Wire, recoverable, target};

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rustfall_llm::{CoordinateSpace, Provider};
use serde_json::{Map, Value, json};

use crate::act::events::OSEvent;
use crate::act::executor::CommandSink;
use crate::act::mapping::Mapping;
use crate::clock::{ActionTiming, SessionClock};
use crate::commands::draw::DrawBudget;
use crate::commands::{Command, MUTATING};
use crate::decide::{Answer, DecideInput, Decider, Question};
use crate::elements::{ElementStore, ElementTable};
use crate::prompt::Platform;
use crate::routines::Recording;
use crate::safety::gate::{MODIFIER_KEYS, SafetyGate, Verdict};
use crate::safety::killswitch::KillSwitch;
use crate::screen::{FrameSource, ScreenFrame};
use crate::tasks::TaskStore;
use crate::telemetry::Telemetry;

pub use crate::clock::timing_table;

/// How long a run that ends on an error or a cancel waits for the move back
/// and release that let go of the mouse.
pub const LET_GO_TIMEOUT: Duration = Duration::from_secs(3);

/// Roles that keep keyboard focus once clicked (Return there submits the
/// field's form or does nothing). "field" and "combobox": the roles the Rust
/// clients (Windows, Linux) report.
pub const TEXT_ROLES: &[&str] = &[
    "AXTextField",
    "AXTextArea",
    "AXSearchField",
    "AXComboBox",
    "field",
    "combobox",
];

#[derive(Clone, Debug)]
pub struct BrainConfig {
    pub max_turns: u32,
    pub max_seconds: f64,
    pub max_tokens: u32,
    pub frames_per_turn: usize,
    pub app_response_timeout_s: f64,
    pub dry_run: bool,
    pub verify_done: bool,
    /// step_done below this: keep going, or report unverified.
    pub done_threshold: f64,
    /// After a turn that acted but did not say done, ask step_done about the
    /// whole task while the next planner turn starts; at or above this the
    /// task ends verified and that turn's commands never run.
    pub early_done_threshold: Option<f64>,
    /// None: on in live mode only.
    pub replan_check: Option<bool>,
    /// Changes smaller than this share of the frame never trigger needs_replan.
    pub replan_min_area: f64,
    pub show_events: bool,
    /// "auto" (the provider's convention), "pixels" or "norm1000".
    pub coordinate_space: String,
    /// The user's spoken language (ISO 639-1, "" = not set).
    pub language: String,
    /// The client's OS; None: the brain's own.
    pub platform: Option<Platform>,
    /// The client draws shapes, cards and ink (capability `draw`).
    pub draw: bool,
    /// The Freefall app client runs the lines: it can `open "Name"`.
    pub app_client: bool,
    /// Background mode: input goes to one app, so system shortcuts are refused.
    pub background: bool,
    /// Guide mode: the teaching prompt, and every line outside the guide
    /// verbs is refused before the gate or the client sees it. A turn that
    /// does not ask to inspect ends the run: the user acts next.
    pub guide: bool,
    /// The model sees its own drawings in the screenshots (`draw.visible`).
    pub draw_visible: bool,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            max_turns: 6,
            max_seconds: 120.0,
            max_tokens: 600,
            frames_per_turn: 1,
            app_response_timeout_s: 1.5,
            dry_run: true,
            verify_done: true,
            done_threshold: 0.5,
            early_done_threshold: Some(0.8),
            replan_check: None,
            replan_min_area: 0.02,
            show_events: true,
            coordinate_space: "auto".into(),
            language: String::new(),
            platform: None,
            draw: true,
            app_client: false,
            background: false,
            guide: false,
            draw_visible: false,
        }
    }
}

impl BrainConfig {
    pub fn platform(&self) -> Platform {
        self.platform.unwrap_or_else(Platform::local)
    }

    /// How key names read: on the OS that runs the lines (the client's when
    /// it named one), where Delete on Windows is forward delete.
    pub fn key_host(&self) -> crate::commands::keys::KeyHost {
        crate::commands::keys::KeyHost {
            windows: self.platform() == Platform::Windows,
        }
    }
}

/// How the planner writes X Y for this provider and setting.
pub fn coordinate_space(provider: &dyn Provider, setting: &str) -> CoordinateSpace {
    match setting {
        "pixels" => CoordinateSpace::Pixels,
        "norm1000" => CoordinateSpace::Norm1000,
        _ => provider.coordinate_space(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Done,
    Asked,
    Unverified,
    MaxTurns,
    Timeout,
    Stopped,
    Stuck,
    Error,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Asked => "asked",
            Self::Unverified => "unverified",
            Self::MaxTurns => "max_turns",
            Self::Timeout => "timeout",
            Self::Stopped => "stopped",
            Self::Stuck => "stuck",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub status: RunStatus,
    pub summary: String,
    pub turns: u32,
    pub commands: usize,
    pub timings: Vec<ActionTiming>,
    pub error: Option<String>,
    /// step_done probability when the model said done.
    pub verified_p: Option<f64>,
}

impl RunResult {
    pub fn new(status: RunStatus) -> Self {
        Self {
            status,
            summary: String::new(),
            turns: 0,
            commands: 0,
            timings: vec![],
            error: None,
            verified_p: None,
        }
    }
}

/// A line after which keyboard focus may be somewhere else.
pub fn moves_focus(cmd: &Command) -> bool {
    match cmd.verb.as_str() {
        "el_focus" | "el_type" | "el_press" | "click" | "double" | "drag" | "open" | "type" => true,
        // Any key but a lone modifier: arrows, Escape, letters with a held Cmd.
        "hold" | "release" => {
            let k = cmd.str("key");
            k == "all" || !MODIFIER_KEYS.contains(&k)
        }
        // Every press but plain modifiers.
        "press" => !press_keys(cmd).iter().all(|k| MODIFIER_KEYS.contains(&k.as_str())),
        _ => false,
    }
}

pub fn press_keys(cmd: &Command) -> Vec<String> {
    cmd.args
        .get("keys")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Shortcuts the system handles, not the app in front. Parsed key names:
/// win and super are `cmd`, alt is `option`, ctrl is `control`.
fn global_combos(platform: Platform) -> &'static [&'static [&'static str]] {
    match platform {
        Platform::Macos => &[
            &["cmd", "space"],
            &["cmd", "option", "space"],
            &["cmd", "tab"],
            &["cmd", "shift", "tab"],
        ],
        Platform::Windows => &[
            &["cmd"],
            &["cmd", "s"],
            &["cmd", "r"],
            &["cmd", "tab"],
            &["control", "escape"],
            &["option", "tab"],
            &["option", "shift", "tab"],
        ],
        Platform::Linux => &[
            &["cmd"],
            &["cmd", "space"],
            &["cmd", "tab"],
            &["option", "tab"],
            &["option", "shift", "tab"],
            &["option", "f2"],
        ],
    }
}

/// A `press` of a system-wide shortcut on this platform.
pub fn global_shortcut(cmd: &Command, platform: Platform) -> bool {
    if cmd.verb != "press" {
        return false;
    }
    let keys: BTreeSet<String> = press_keys(cmd)
        .into_iter()
        .map(|k| match k.strip_prefix("right") {
            Some(rest) if k != "right" => rest.to_string(),
            _ => k,
        })
        .collect();
    global_combos(platform).iter().any(|combo| {
        let c: BTreeSet<String> = combo.iter().map(|s| s.to_string()).collect();
        c == keys
    })
}

fn app_name(s: &str) -> String {
    let lower = crate::commands::text::py_strip(s).to_lowercase();
    let lower = lower.strip_suffix(".app").unwrap_or(&lower);
    crate::commands::text::py_strip(lower).to_string()
}

/// Is `front` (the frontmost app) what `open "opened"` asked for? Loose:
/// "Chrome" matches "Google Chrome"; a folder opens in Finder.
pub fn same_app(opened: &str, front: &str) -> bool {
    let (a, b) = (app_name(opened), app_name(front));
    !a.is_empty() && !b.is_empty() && (b.contains(&a) || a.contains(&b) || b == "finder")
}

pub type Printer = Box<dyn Fn(&str) + Send + Sync>;
/// The pointer in global points, when known.
pub type CursorFn = Box<dyn Fn() -> Option<(f64, f64)> + Send + Sync>;
pub type ConfirmFuture = Pin<Box<dyn Future<Output = bool> + Send>>;
/// Asks the user about a line the gate wants confirmed (live mode).
pub type Confirm = Arc<dyn Fn(Command, Verdict) -> ConfirmFuture + Send + Sync>;

/// Prints with the session time in front, like the Python Printer.
pub fn stdout_printer(clock: SessionClock) -> Printer {
    Box::new(move |msg| println!("[{:7.3}] {msg}", clock.now()))
}

/// A gate verdict that is being worked out, or is known.
pub(crate) enum Assessment {
    None,
    Pending(tokio::task::JoinHandle<Verdict>),
    Ready(Verdict),
}

impl Assessment {
    fn cancel(self) {
        if let Assessment::Pending(h) = self {
            h.abort();
        }
    }
}

/// Mutable run state. Never held across an await.
#[derive(Default)]
pub(crate) struct State {
    pub task: String,
    pub task_from_partial: bool,
    pub note_task_id: Option<i64>,
    pointer_at: Option<(i64, i64)>,
    focus: Option<Map<String, Value>>,
    client_stale: bool,
    planned_held: BTreeSet<String>,
    hold_points: HashMap<u64, Option<(i64, i64)>>,
    held_at: Option<(i64, i64)>,
    focus_moved_at: Option<Instant>,
    releasing: bool,
    moving_back: bool,
    pub confirmed: Vec<String>,
    pub feedback: Vec<String>,
    pub transcript: Vec<String>,
    pub hints: Vec<String>,
    /// Hints that reach the model but stay out of run logs (the user's memory).
    pub private_hints: Vec<String>,
    extra_images: Vec<ScreenFrame>,
    done_summary: Option<String>,
    last_dispatch_t: Option<f64>,
    last_posted_client_t: Option<f64>,
    last_mutating_cmd: Option<Command>,
    changes_at_mutation: Option<u64>,
    seq_at_mutation: Option<u64>,
    turn_mutated: bool,
    refused_turn: bool,
    opened: Option<String>,
    pub said: Vec<String>,
    turn_verbs: BTreeSet<String>,
    draw_budget: DrawBudget,
    turn_actions: Vec<String>,
    prev_actions: Vec<String>,
    repeat_streak: u32,
    repeat_blocked: Vec<String>,
    /// The element table shown to the model this turn.
    pub(crate) table: Option<Arc<ElementTable>>,
    /// Guide: this turn asked to inspect, so another turn follows.
    inspected: bool,
    /// Guide: this turn had a line that was not refused.
    showed: bool,
}

pub struct Brain {
    pub provider: Arc<dyn Provider>,
    pub decider: Option<Arc<dyn Decider>>,
    pub ring: Arc<dyn FrameSource>,
    pub executor: Arc<dyn CommandSink>,
    pub gate: Arc<SafetyGate>,
    pub clock: SessionClock,
    pub telemetry: Option<Arc<Telemetry>>,
    pub tasks: Arc<Mutex<TaskStore>>,
    pub killswitch: Arc<KillSwitch>,
    pub cfg: BrainConfig,
    pub print: Printer,
    pub cursor: Option<CursorFn>,
    /// Seconds since the user's last own input.
    pub user_idle: Option<Box<dyn Fn() -> f64 + Send + Sync>>,
    pub confirm: Option<Confirm>,
    /// A line that is denied, declined or fails stops the run: the lines
    /// after it were planned on it having run.
    pub stops_on_refused_line: bool,
    /// Set when the lines run on a remote client (`serve`).
    pub wire: Option<Arc<dyn Wire>>,
    /// Accessibility element tables from the client; None: coordinates only.
    pub elements: Option<Arc<ElementStore>>,
    /// The steps of this task, kept to offer it as a routine when it ends well.
    pub recording: Mutex<Option<Recording>>,
    /// The pointer lane for `point "..."` lines; None: not available here.
    pub pointer: Option<Arc<dyn crate::point::Pointer>>,
    /// The user's per-app notes; None: none are sent.
    pub app_notes: Option<crate::app_notes::AppNotes>,
    recoveries: AtomicU32,
    space: CoordinateSpace,
    interrupted: AtomicBool,
    hold: tokio::sync::watch::Sender<bool>,
    next_timing: AtomicU64,
    timings: Arc<Mutex<Vec<ActionTiming>>>,
    watchers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub(crate) st: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Brain {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: Arc<dyn Provider>,
        decider: Option<Arc<dyn Decider>>,
        ring: Arc<dyn FrameSource>,
        executor: Arc<dyn CommandSink>,
        gate: Arc<SafetyGate>,
        clock: SessionClock,
        tasks: Option<TaskStore>,
        cfg: BrainConfig,
    ) -> Self {
        let space = coordinate_space(provider.as_ref(), &cfg.coordinate_space);
        let tasks = tasks.unwrap_or_else(|| TaskStore::in_memory("").expect("in-memory task store"));
        let killswitch = executor.killswitch();
        Self {
            provider,
            decider,
            ring,
            executor,
            gate,
            clock,
            telemetry: None,
            tasks: Arc::new(Mutex::new(tasks)),
            killswitch,
            cfg,
            print: stdout_printer(clock),
            cursor: None,
            user_idle: None,
            confirm: None,
            stops_on_refused_line: true,
            wire: None,
            elements: None,
            recording: Mutex::new(None),
            pointer: None,
            app_notes: None,
            recoveries: AtomicU32::new(0),
            space,
            interrupted: AtomicBool::new(false),
            hold: tokio::sync::watch::channel(true).0,
            next_timing: AtomicU64::new(1),
            timings: Arc::default(),
            watchers: Mutex::default(),
            st: Mutex::default(),
        }
    }

    pub fn space(&self) -> CoordinateSpace {
        self.space
    }

    pub(crate) fn st(&self) -> MutexGuard<'_, State> {
        lock(&self.st)
    }

    pub(crate) fn tasks(&self) -> MutexGuard<'_, TaskStore> {
        lock(&self.tasks)
    }

    pub fn timings(&self) -> Vec<ActionTiming> {
        lock(&self.timings).clone()
    }

    pub fn confirmed(&self) -> Vec<String> {
        self.st().confirmed.clone()
    }

    pub fn said(&self) -> Vec<String> {
        self.st().said.clone()
    }

    /// The mouse button is down after a `hold mouse` that ran.
    pub fn holds_mouse(&self) -> bool {
        self.st().held_at.is_some()
    }

    /// Run log notes go to the task the CLI created (other processes share the database).
    pub fn set_note_task(&self, id: Option<i64>) {
        self.st().note_task_id = id;
    }

    pub(crate) fn say(&self, msg: &str) {
        (self.print)(msg);
    }

    pub(crate) fn log(&self, type_: &str, fields: Value) {
        if let Some(t) = &self.telemetry {
            t.event(type_, fields);
        }
    }

    pub(crate) fn timing(&self, turn: u32, index: u32, command: &str) -> ActionTiming {
        ActionTiming {
            id: self.next_timing.fetch_add(1, Ordering::Relaxed),
            turn,
            index,
            command: command.to_string(),
            ..Default::default()
        }
    }

    pub(crate) fn finish_timing(&self, timing: ActionTiming) {
        lock(&self.timings).push(timing);
    }

    pub(crate) fn last_timing_is(&self, id: u64) -> Option<ActionTiming> {
        lock(&self.timings).last().filter(|t| t.id == id).cloned()
    }

    pub(crate) fn stopped(&self) -> bool {
        self.killswitch.stopped() || self.interrupted.load(Ordering::SeqCst)
    }

    pub fn is_interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// The user took over (from an input monitor, any thread).
    pub fn interrupt(&self, reason: &str) {
        self.interrupted.store(true, Ordering::SeqCst);
        self.log("interrupt", json!({"reason": reason}));
    }

    /// A final transcript. If the task started from a partial, upgrade it.
    pub fn add_utterance(&self, text: &str) {
        let mut st = self.st();
        st.transcript.push(text.to_string());
        if st.task_from_partial && !st.task.is_empty() {
            st.task_from_partial = false;
            let full = crate::commands::text::py_strip(text);
            if full != crate::commands::text::py_strip(&st.task) {
                st.feedback.push(format!(
                    "The user finished speaking; full request: {}",
                    crate::commands::text::py_repr(text)
                ));
                st.task = text.to_string();
            }
        }
    }

    pub fn hints(&self) -> Vec<String> {
        self.st().hints.clone()
    }

    pub fn add_hint(&self, hint: &str, private: bool) {
        let mut st = self.st();
        st.hints.push(hint.to_string());
        if private {
            st.private_hints.push(hint.to_string());
        }
    }

    fn cursor_px(&self, frame: &ScreenFrame) -> Option<(i64, i64)> {
        let cursor = self.cursor.as_ref()?;
        frame.display?;
        let (gx, gy) = cursor()?;
        Mapping::for_frame(frame).to_shot(gx, gy)
    }

    /// Ask the decider, within 8 s. None when there is none or it failed.
    pub(crate) async fn decide(
        &self,
        questions: &[Question],
        text: &str,
        images: &[ScreenFrame],
    ) -> Option<Vec<Answer>> {
        let decider = self.decider.as_ref()?;
        let names: Vec<&str> = questions.iter().map(|q| q.name.as_str()).collect();
        let imgs: Vec<rustfall_llm::Frame> = images.iter().map(|f| f.image.clone()).collect();
        let t0 = Instant::now();
        let input = DecideInput {
            text,
            images: &imgs,
            state: None,
        };
        let result = tokio::time::timeout(Duration::from_secs(8), decider.decide(questions, input)).await;
        let answers = match result {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => {
                let msg = e.to_string();
                self.say(&format!("decide {} failed: {}", names.join(","), take(&msg, 120)));
                self.log("decision_error", json!({"questions": names, "error": take(&msg, 300)}));
                return None;
            }
            Err(_) => {
                self.say(&format!("decide {} failed: TimeoutError: ", names.join(",")));
                self.log("decision_error", json!({"questions": names, "error": ""}));
                return None;
            }
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let logged: Vec<Value> = answers
            .iter()
            .map(|a| {
                let mut m = Map::new();
                m.insert("name".into(), json!(a.name));
                m.insert("kind".into(), json!(a.kind));
                for (k, v) in [("probability", a.probability), ("confidence", a.confidence)] {
                    if let Some(v) = v {
                        m.insert(k.into(), json!(v));
                    }
                }
                if let Some(c) = &a.choice {
                    m.insert("choice".into(), json!(c));
                }
                if let Some(s) = &a.score {
                    m.insert("score".into(), s.clone());
                }
                m.insert("latency_ms".into(), json!(a.latency_ms));
                m.insert("backend".into(), json!(a.backend));
                Value::Object(m)
            })
            .collect();
        self.log(
            "decision",
            json!({"backend": decider.name(), "ms": crate::clock::py_round(ms, 1), "answers": logged}),
        );
        Some(answers)
    }

    /// Let go of held input now and say what went out.
    pub(crate) fn release_held(&self) {
        let released = self.executor.release_all();
        if !released.is_empty() {
            let evs: Vec<String> = released.iter().map(OSEvent::describe).collect();
            self.say(&format!("released held input: {}", evs.join(" ")));
        }
    }
}

pub(crate) fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub(crate) fn mutating(verb: &str) -> bool {
    MUTATING.contains(&verb)
}

#[cfg(test)]
mod tests;
