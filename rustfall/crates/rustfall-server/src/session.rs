//! One app, one task store and at most one acting turn at a time
//! (`server/session.py`).
//!
//! Not here yet: Live (M3c), which answers with a clear error instead.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use rustfall_brain::app_notes::AppNotes;
use rustfall_brain::brain::{Brain, BrainConfig, Confirm, ConfirmFuture, RunResult, RunStatus, Wire};
use rustfall_brain::clock::SessionClock;
use rustfall_brain::commands::keys::KeyHost;
use rustfall_brain::commands::text::{char_printable, clen, py_repr, py_strip, quote, take_chars};
use rustfall_brain::commands::{Command, MAX_TYPE_CHARS, describe_command, draw};
use rustfall_brain::decide::{Decider, decider_spec, get_decider};
use rustfall_brain::elements::ElementStore;
use rustfall_brain::instant::{self, Intent};
use rustfall_brain::prompt::{Platform, normalize_language};
use rustfall_brain::routines::{Recording, Routine};
use rustfall_brain::safety::gate::{GateOptions, Keys, MODIFIER_KEYS, SafetyGate, Verdict};
use rustfall_brain::screen::{FrameRing, FrameSource, ScreenFrame};
use rustfall_brain::tasks::{Task, TaskStore};
use rustfall_brain::telemetry::Telemetry;
use rustfall_config::i18n::Lang;
use rustfall_config::{Config, Env, split_spec};
use rustfall_live::LiveAgent;
use rustfall_llm::{CoordinateSpace, Provider};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use rustfall_voice::stt::{SttError, make_stt, transcription_error};
use rustfall_voice::utterance::{clean_transcript, heard_speech, is_stop};

use crate::hints::{self, BACKGROUND_HINT, Earlier, HISTORY_TTL_S, MAX_MEMORY_CHARS, TASK_HISTORY};
use crate::protocol::{AUDIO_IN, BRAIN, MODES, MediaHeader, SCREEN_FRAME, envelope, hex_id, pack_media, parse_media};
use crate::routines;
use crate::sink::WireSink;

/// A client.state this long after a line moved focus reflects it.
pub const FOCUS_REPORT_LAG_S: f64 = 1.2;
/// Planners that get ready when the session opens.
const WARM_VENDORS: &[&str] = &["chatgpt", "codex"];
/// Longest push to talk accepted (24 kHz PCM16).
pub const MAX_TALK_S: usize = 120;

/// Why a push-to-talk utterance did not become a task.
enum Heard {
    Stt(SttError),
    Start(SessionError),
}
pub const CONFIRM_TIMEOUT_S: f64 = 60.0;

pub const DRY_RUN_ONLY: &str = "The Demo model is scripted and runs in dry-run only. Switch to Dry-run, or pick a \
real model for Background or Drive.";

/// How the apps name each keyed vendor (Settings > Models).
const VENDOR_NAMES: &[(&str, &str)] = &[
    ("openrouter", "OpenRouter"),
    ("openai", "OpenAI"),
    ("anthropic", "Anthropic"),
    ("gemini", "Gemini"),
    ("deepseek", "DeepSeek"),
    ("vercel", "Vercel AI Gateway"),
    ("typesafe", "Typesafe"),
];

/// The server's settings: the config file plus where key env vars are read.
pub struct ServerConfig {
    pub cfg: Config,
    pub env: Box<dyn Env + Send + Sync>,
    /// Builds the planner instead of `cfg.provider` (tests, benches).
    pub provider: Option<ProviderFactory>,
    /// The pointer lane instead of `cfg.pointer` (tests).
    pub pointer: Option<PointerFactory>,
}

pub type ProviderFactory = Box<dyn Fn() -> Box<dyn rustfall_llm::Provider> + Send + Sync>;
pub type PointerFactory = Box<dyn Fn() -> Arc<dyn rustfall_brain::point::Pointer> + Send + Sync>;

impl ServerConfig {
    pub fn new(cfg: Config, env: Box<dyn Env + Send + Sync>) -> Self {
        Self {
            cfg,
            env,
            provider: None,
            pointer: None,
        }
    }

    /// Values of every key env var that is set: scrubbed from error text.
    pub fn secrets(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .cfg
            .key_envs
            .values()
            .flatten()
            .filter_map(|name| self.env.get(name))
            .filter(|v| !v.is_empty())
            .collect();
        out.extend(
            std::env::vars()
                .filter(|(k, v)| rustfall_llm::redact::secret_env_name(k) && !v.is_empty())
                .map(|(_, v)| v),
        );
        out
    }
}

/// Why an event was refused. The hub turns each into an `error` event.
#[derive(Debug, PartialEq)]
pub enum SessionError {
    /// `bad_event`: invalid, out of place, or the session is busy.
    Bad(String),
    /// A scripted (fake:) planner asked to act outside dry-run.
    DryRunOnly,
    /// The chosen model needs an API key that is not set.
    MissingKey(String),
    /// A feature this brain does not have yet, or a model that cannot start.
    Failed { code: &'static str, message: String },
}

impl SessionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Bad(_) => "bad_event",
            Self::DryRunOnly => "dry_run_only",
            Self::MissingKey(_) => "missing_key",
            Self::Failed { code, .. } => code,
        }
    }

    /// What the client shows. Invalid events all read the same.
    /// The reason itself (a refused event's own words).
    pub fn why(&self) -> String {
        match self {
            Self::Bad(why) => why.clone(),
            other => other.message(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Bad(_) => "Invalid event or busy session".into(),
            Self::DryRunOnly => DRY_RUN_ONLY.into(),
            Self::MissingKey(m) | Self::Failed { message: m, .. } => m.clone(),
        }
    }
}

fn bad(why: impl Into<String>) -> SessionError {
    SessionError::Bad(why.into())
}

type Res<T> = Result<T, SessionError>;

/// What the hub's writer sends to the client.
#[derive(Debug, PartialEq)]
pub enum Out {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

/// A JSON integer (never a bool or a float), as Python's `type(v) is int`.
fn py_int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) if n.is_i64() => n.as_i64(),
        _ => None,
    }
}

/// Python's `int(v)` for a task id.
fn int_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && f.abs() < 9.0e18)
                .map(|f| f.trunc() as i64)
        }),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => py_strip(s).replace('_', "").parse().ok(),
        _ => None,
    }
}

/// A finite number, not a bool.
fn finite(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        _ => None,
    }
}

/// A client-sent {x, y} in global points.
fn point(v: Option<&Value>) -> Option<(f64, f64)> {
    let o = v?.as_object()?;
    Some((finite(o.get("x"))?, finite(o.get("y"))?))
}

/// c_000000000012 -> 12; 0 for anything else (no command run yet).
pub fn cmd_serial(v: Option<&Value>) -> u64 {
    match v.and_then(Value::as_str) {
        Some(s) if s.len() <= 24 => s
            .strip_prefix("c_")
            .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|d| d.parse().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

/// Providers that replay a fixed script instead of looking at the screen.
pub fn scripted(spec: &str) -> bool {
    split_spec(spec).0 == "fake"
}

/// The vendor whose key a planner spec needs; None for local servers,
/// scripted models and configured `[providers.NAME]` (their own rules).
fn key_vendor(spec: &str, cfg: &Config) -> Option<&'static str> {
    let (vendor, _) = split_spec(spec);
    if cfg.providers.contains_key(&vendor) {
        return None;
    }
    Some(match vendor.as_str() {
        "openai" | "openai-responses" => "openai",
        "anthropic" | "claude" => "anthropic",
        "gemini" | "google" => "gemini",
        "openrouter" => "openrouter",
        "deepseek" => "deepseek",
        "vercel" => "vercel",
        _ => return None,
    })
}

/// Speech to text that stays on this machine.
pub(crate) fn voice_stays_local(cfg: &Config) -> bool {
    matches!(
        split_spec(&cfg.stt).0.as_str(),
        "whisper-local" | "parakeet" | "canary" | "whisper"
    )
}

#[derive(Default)]
struct St {
    mode: String,
    modes: BTreeSet<String>,
    consent: bool,
    serial: u64,
    cmd_id: String,
    sent_cmd_id: Option<String>,
    job: Option<JoinHandle<()>>,
    /// The chosen planner getting ready (the ChatGPT plan's Codex app-server).
    warming: Option<JoinHandle<()>>,
    job_brain: Option<Arc<Brain>>,
    /// The running task's brain, for draw.event feedback.
    planning: Option<Arc<Brain>>,
    current: Option<i64>,
    stopping: bool,
    letting_go: bool,
    stopped: BTreeSet<i64>,
    state: Map<String, Value>,
    /// Session time of the last client.state.
    state_t: f64,
    /// When and after which command a line last moved keyboard focus.
    focus_moved_t: Option<f64>,
    focus_moved_serial: u64,
    status: String,
    fresh_after: Option<f64>,
    display: i64,
    displays: BTreeMap<i64, Value>,
    target_app: Option<String>,
    capture_mode: String,
    confirmations: bool,
    /// Per-app notes go to the model (config, unless session.create turns them off).
    app_notes: bool,
    /// The language of error and notice texts ([`Lang::tr`]).
    lang: Lang,
    platform: Option<Platform>,
    capabilities: BTreeSet<String>,
    /// Push-to-talk PCM16 at 24 kHz since the last input.audio.end.
    audio: Vec<u8>,
    /// Push to talk ran past MAX_TALK_S: the rest is dropped and input.audio.end says so.
    audio_overflow: bool,
    /// The utterance being transcribed (at most one at a time).
    transcription: Option<JoinHandle<()>>,
    memory: String,
    /// Acting modes: (time, mode, earlier task), oldest first; kept only while memory is on.
    history: Vec<(f64, String, Earlier)>,
    user_tasks: BTreeSet<i64>,
    /// draw.event feedback that arrived between tasks (the next task's hints).
    draw_notes: Vec<String>,
    /// The pointer sent with the current request.
    request_pointer: Option<(f64, f64)>,
    /// (session clock, dx, dy) of the last scroll that ran: "again".
    last_scroll: Option<(f64, i64, i64)>,
    /// Guide mode: (question, what was said and shown), oldest first.
    guide_history: Vec<(String, String)>,
    /// Named routines from this client only (`routines.set`), by lookup key.
    routines: HashMap<String, Routine>,
    /// The always-on live session, when one runs.
    live: Option<Arc<LiveAgent>>,
    /// A live `act` holds the session's one acting turn.
    acting: bool,
}

pub struct Session {
    pub id: String,
    pub cfg: Arc<ServerConfig>,
    pub clock: SessionClock,
    pub ring: Arc<FrameRing>,
    pub tasks: Arc<Mutex<TaskStore>>,
    /// Keys the gate approved holding, shared by every brain of this session.
    held: Arc<Mutex<Keys>>,
    /// Accessibility element tables (ax.elements) from a target-app client.
    pub elements: Arc<ElementStore>,
    /// The session's JSONL timing log (config `log_sessions`, `serve --runs-dir`).
    pub telemetry: Option<Arc<Telemetry>>,
    out: mpsc::UnboundedSender<Out>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    st: Mutex<St>,
    /// Sequence numbers of media frames to the client (the model's voice).
    media_seq: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the user reads when an instant command did not run, by error code.
/// Earlier question/answer pairs a Guide follow-up sees.
pub const GUIDE_HISTORY: usize = 6;

const INSTANT_ERRORS: &[(&str, &str)] = &[
    (
        "open_scheme_refused",
        "only HTTP, HTTPS and mailto drafts are supported",
    ),
    ("open_invalid_url", "check the link or mail address"),
    ("open_not_found", "no app or folder by that name"),
    ("off_target_app", "this session only acts in its target app"),
    ("stale_target", "the screen changed; try again"),
    ("mode_unavailable", "that mode is not available"),
    (
        "guide_mode",
        "Guide mode never acts; switch to Background or Drive to run it",
    ),
];

/// How an instant command ended early.
enum Outcome {
    /// A matched command that cannot run here; the message is for the user.
    Instant(String),
    Crash(String),
}

/// The planner stand-in for instant commands: they never call a model.
struct NoModel;

impl Provider for NoModel {
    fn name(&self) -> &str {
        "instant"
    }

    fn format(&self) -> Option<rustfall_llm::WireFormat> {
        None
    }

    fn base_url(&self) -> &str {
        ""
    }

    fn supports_images(&self) -> bool {
        false
    }

    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }

    fn stream(&self, _req: rustfall_llm::Request) -> rustfall_llm::EventStream {
        let err = rustfall_llm::ProviderError::Failed("instant commands never call a model".into());
        Box::pin(futures_util::stream::once(async move { Err(err) }))
    }
}

/// A global point (Quartz points) in pixels of `frame`, or None when
/// outside it. A cropped frame (target-app capture) carries `region`
/// [x, y, w, h] in global points; a whole-display frame maps through its
/// display's origin and size from `session.create`.
pub fn pointer_in_frame(gx: f64, gy: f64, frame: &ScreenFrame, displays: &BTreeMap<i64, Value>) -> Option<(i64, i64)> {
    if !(gx.is_finite() && gy.is_finite()) {
        return None;
    }
    let num = |v: Option<&Value>| match v? {
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    let region = frame.meta.get("region").and_then(Value::as_array).and_then(|r| {
        let v: Vec<f64> = r.iter().filter_map(|x| num(Some(x))).collect();
        (r.len() == 4 && v.len() == 4).then_some(v)
    });
    let (ox, oy, w_pt, h_pt) = match region {
        Some(r) => (r[0], r[1], r[2], r[3]),
        None => {
            let id = frame.meta.get("display").and_then(Value::as_i64)?;
            let d = displays.get(&id)?;
            let origin = d.get("origin").and_then(Value::as_array)?;
            (
                num(origin.first())?,
                num(origin.get(1))?,
                num(d.get("width_pt"))?,
                num(d.get("height_pt"))?,
            )
        }
    };
    if !(w_pt > 0.0 && h_pt > 0.0) {
        return None;
    }
    let (lx, ly) = (gx - ox, gy - oy);
    if !((0.0..w_pt).contains(&lx) && (0.0..h_pt).contains(&ly)) {
        return None;
    }
    Some((
        (lx * f64::from(frame.width()) / w_pt) as i64,
        (ly * f64::from(frame.height()) / h_pt) as i64,
    ))
}

/// Gives the acting turn back, also when a live tool is cancelled.
pub(crate) struct ActingTurn<'a>(&'a Session);

impl Drop for ActingTurn<'_> {
    fn drop(&mut self) {
        self.0.st().acting = false;
    }
}

/// Removes a pending request when its waiter goes away (answered, timed out or cancelled).
struct Pending<'a>(&'a Session, String);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        lock(&self.0.pending).remove(&self.1);
    }
}

impl Session {
    pub fn new(cfg: Arc<ServerConfig>, out: mpsc::UnboundedSender<Out>) -> Arc<Self> {
        let ring = Arc::new(FrameRing::new(cfg.cfg.ring_size));
        let tasks = TaskStore::in_memory("").expect("in-memory task store");
        let st = St {
            mode: "dry-run".into(),
            modes: BTreeSet::from(["dry-run".to_string()]),
            status: "Listening".into(),
            capture_mode: "screen".into(),
            confirmations: cfg.cfg.confirmations,
            app_notes: cfg.cfg.app_notes,
            lang: cfg.cfg.ui_lang(cfg.env.as_ref()),
            ..St::default()
        };
        let id = format!("s_{}", hex_id());
        let clock = SessionClock::new();
        let telemetry = cfg.cfg.log_sessions.then(|| {
            match Telemetry::open(Path::new(&cfg.cfg.runs_dir), clock, Some(id.clone())) {
                Ok(t) => Some(Arc::new(t)),
                Err(e) => {
                    eprintln!("session log off: cannot write to {}: {e}", cfg.cfg.runs_dir);
                    None
                }
            }
        });
        Arc::new(Self {
            id,
            cfg,
            clock,
            ring,
            elements: Arc::default(),
            telemetry: telemetry.flatten(),
            tasks: Arc::new(Mutex::new(tasks)),
            held: Arc::default(),
            out,
            pending: Mutex::default(),
            st: Mutex::new(st),
            media_seq: AtomicU32::new(0),
        })
    }

    fn st(&self) -> MutexGuard<'_, St> {
        lock(&self.st)
    }

    pub(crate) fn config(&self) -> &Config {
        &self.cfg.cfg
    }

    // ----------------------------------------------------------- the wire

    pub fn emit(&self, kind: &str, data: Value) {
        let _ = self
            .out
            .send(Out::Text(envelope(kind, &self.id, self.clock.now(), data)));
    }

    /// A binary frame to the client (kind 3: the model's voice, PCM16 24 kHz).
    pub fn emit_media(&self, kind: u8, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let seq = self.media_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let h = MediaHeader {
            kind,
            ts: self.clock.now(),
            seq,
        };
        let _ = self.out.send(Out::Binary(pack_media(h, payload)));
    }

    /// An error for the user: the code stays as it is, the message is
    /// written in the session's language.
    pub fn emit_error(&self, code: &str, message: &str) {
        let message = self.lang().tr(message);
        self.emit("error", json!({"code": code, "message": message}));
    }

    /// The language of this session's error and notice texts.
    pub fn lang(&self) -> Lang {
        self.st().lang
    }

    pub fn label(&self, value: &str) {
        if value == "Paused" || value == "Listening" {
            lock(&self.held).clear();
        }
        let changed = {
            let mut st = self.st();
            let changed = st.status != value;
            st.status = value.to_string();
            changed
        };
        if changed {
            self.emit("computer.label.updated", json!({"label": value}));
        }
    }

    pub fn status(&self) -> String {
        self.st().status.clone()
    }

    /// Send an event and wait up to `timeout_s` for the reply that names `key`.
    pub async fn request(&self, key: &str, kind: &str, timeout_s: f64, data: Value) -> Option<Value> {
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(key.to_string(), tx);
        let _guard = Pending(self, key.to_string());
        self.emit(kind, data);
        tokio::time::timeout(Duration::from_secs_f64(timeout_s), rx)
            .await
            .ok()
            .and_then(Result::ok)
    }

    pub fn resolve(&self, key: &str, value: Value) {
        if let Some(tx) = lock(&self.pending).remove(key) {
            let _ = tx.send(value);
        }
    }

    pub fn mode(&self) -> String {
        self.st().mode.clone()
    }

    pub fn cmd_id(&self) -> String {
        self.st().cmd_id.clone()
    }

    pub fn set_sent_cmd_id(&self, id: &str) {
        self.st().sent_cmd_id = Some(id.to_string());
    }

    pub fn validate_mode(&self, mode: &str) -> Result<(), String> {
        let st = self.st();
        if !MODES.contains(&mode) || !st.modes.contains(mode) {
            return Err("mode unavailable on this client".into());
        }
        if mode == "drive" && !st.consent {
            return Err("drive requires explicit app consent".into());
        }
        Ok(())
    }

    /// May a scripted model (fake:) send input in `mode`? Dry-run and Guide
    /// always (Guide never sends input); background only for a client that
    /// limits capture and input to one declared app.
    pub fn scripted_ok(&self, mode: &str) -> bool {
        mode == "dry-run" || mode == "guide" || (mode == "background" && self.st().target_app.is_some())
    }

    /// The keys the client says are down, as it named them.
    pub fn reported_held_list(&self) -> Vec<String> {
        match self.st().state.get("held") {
            Some(Value::Array(a)) => a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect(),
            _ => vec![],
        }
    }

    /// The keys the client says are down, named as the gate names them
    /// (mouse_left is the mouse). A report the gate cannot read counts as
    /// every modifier held.
    pub fn reported_held(&self) -> Keys {
        let st = self.st();
        let names = match st.state.get("held") {
            None | Some(Value::Null) => return Keys::new(),
            Some(Value::Array(a)) if a.iter().all(Value::is_string) => a,
            _ => return MODIFIER_KEYS.iter().map(|k| k.to_string()).collect(),
        };
        names
            .iter()
            .filter_map(Value::as_str)
            .map(|k| {
                if k.starts_with("mouse") {
                    "mouse".to_string()
                } else {
                    k.to_string()
                }
            })
            .collect()
    }

    // ---------------------------------------------------------- the tasks

    fn describe(&self, t: &Task) -> Value {
        let notes = lock(&self.tasks).notes(Some(t.id), 10).unwrap_or_default();
        let st = self.st();
        json!({
            "task_id": t.id,
            "title": t.title,
            "state": if st.stopped.contains(&t.id) { "stopped" } else { t.status.as_str() },
            "notes": notes,
            // "user": typed or re-activated in the app. The app's memory
            // keeps only these, never a task the model added.
            "origin": if st.user_tasks.contains(&t.id) { "user" } else { "model" },
        })
    }

    pub fn publish_tasks(&self) {
        self.publish_tasks_with(None);
    }

    /// Every task as `task.updated` describes it.
    pub fn task_list(&self) -> Value {
        let list = lock(&self.tasks).list(None).unwrap_or_default();
        Value::Array(list.iter().map(|t| self.describe(t)).collect())
    }

    /// One task as `task.updated` describes it.
    pub fn task_described(&self, id: i64) -> Option<Value> {
        let t = lock(&self.tasks).get(id).ok().flatten()?;
        Some(self.describe(&t))
    }

    /// Select a mode while idle (the control channel; only the app grants Drive).
    pub fn set_mode(&self, mode: &str) -> Res<()> {
        self.idle()?;
        self.validate_mode(mode).map_err(bad)?;
        self.st().mode = mode.to_string();
        Ok(())
    }

    /// Direct lines as the session job (MCP act): Stop cancels it, and the
    /// receiver then sees the sender dropped.
    pub fn act_job(
        self: &Arc<Self>,
        lines: Vec<String>,
    ) -> Res<tokio::sync::oneshot::Receiver<Result<Vec<String>, String>>> {
        self.idle()?;
        let mode = self.mode();
        self.validate_mode(&mode).map_err(bad)?;
        let b = self.brain(false)?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let me = self.clone();
        let brain = b.clone();
        let job = tokio::spawn(async move {
            let out = match me.fresh().await {
                Ok(()) => brain.raw(&lines).await,
                Err(e) => Err(e),
            };
            let _ = tx.send(out);
        });
        let mut st = self.st();
        st.job = Some(job);
        st.job_brain = Some(b);
        Ok(rx)
    }

    /// Every task; the one that just completed carries the routine it offers.
    fn publish_tasks_with(&self, completed: Option<(i64, Option<Routine>)>) {
        let list = lock(&self.tasks).list(None).unwrap_or_default();
        for t in &list {
            let mut data = self.describe(t);
            if let Some((id, Some(routine))) = &completed
                && *id == t.id
                && data["state"] == "done"
            {
                data["routine"] = routine.payload();
            }
            self.emit("task.updated", data);
        }
    }

    /// Frames show only the target app's windows (Private mode).
    fn private_capture(&self) -> bool {
        let st = self.st();
        st.target_app.is_some() && st.capture_mode == "app"
    }

    // ------------------------------------------------------ session.create

    pub fn create(&self, d: &Map<String, Value>) -> Res<()> {
        let empty = Value::Array(vec![]);
        let modes = d.get("modes").unwrap_or(&empty);
        let displays = d.get("displays").unwrap_or(&empty);
        let (Some(modes), Some(displays)) = (modes.as_array(), displays.as_array()) else {
            return Err(bad("invalid session capabilities"));
        };
        let first_id = match displays.first() {
            None => None,
            Some(first) => match py_int(first.get("id")) {
                Some(id) if (0..=0xFFFF_FFFF).contains(&id) => Some(id),
                _ => return Err(bad("invalid display")),
            },
        };
        let capabilities: BTreeSet<String> = match d.get("capabilities") {
            None => BTreeSet::new(),
            Some(Value::Array(a)) => a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect(),
            Some(_) => return Err(bad("invalid capabilities")),
        };
        let target = match d.get("target_app") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if clen(s) <= 256 && s.chars().all(char_printable) => {
                (!py_strip(s).is_empty()).then(|| s.clone())
            }
            Some(_) => return Err(bad("invalid target_app")),
        };
        let capture = match d.get("capture") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "screen" || s == "app" => Some(s.clone()),
            Some(_) => return Err(bad("invalid capture")),
        };
        let platform = match d.get("platform") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(Platform::parse(s).ok_or_else(|| bad("invalid platform"))?),
            Some(_) => return Err(bad("invalid platform")),
        };
        let mode = match d.get("mode") {
            None => "dry-run".to_string(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(bad("invalid mode")),
        };
        {
            let mut st = self.st();
            st.modes = modes
                .iter()
                .filter_map(Value::as_str)
                .filter(|m| MODES.contains(m))
                .map(str::to_string)
                .collect();
            st.modes.insert("dry-run".into());
            st.consent = d.get("drive_consent") == Some(&Value::Bool(true));
            st.mode = mode.clone();
        }
        self.validate_mode(&mode).map_err(bad)?;
        let mut st = self.st();
        if let Some(id) = first_id {
            st.display = id;
        }
        st.displays = displays
            .iter()
            .filter_map(|v| Some((py_int(v.get("id"))?, v.clone())))
            .collect();
        st.capabilities = capabilities;
        // Clients from before capture modes limited capture to the target app.
        st.capture_mode = capture.unwrap_or_else(|| if target.is_some() { "app" } else { "screen" }.into());
        st.target_app = target;
        if d.get("confirmations") == Some(&Value::Bool(false)) {
            st.confirmations = false;
        }
        if d.get("app_notes") == Some(&Value::Bool(false)) {
            st.app_notes = false;
        }
        // The app's display language; absent or unknown keeps the brain's.
        if let Some(lang) = d.get("ui_language").and_then(Value::as_str).and_then(Lang::parse) {
            st.lang = lang;
        }
        st.platform = platform;
        let status = st.status.clone();
        drop(st);
        let cfg = self.config();
        let mut created = json!({
            "session": self.id,
            "brain": BRAIN,
            "provider": cfg.provider,
            "decider": cfg.decider,
            // Speech to text runs on this machine: the app says "your
            // voice stays on this Mac" only when its brain reports this.
            "voice_local": voice_stays_local(cfg),
            "ui_language": self.lang().code(),
        });
        if self.st().capabilities.contains("routines") {
            created["routines"] = json!(true);
        }
        self.emit("session.created", created);
        self.emit("computer.label.updated", json!({"label": status}));
        self.warm_provider();
        Ok(())
    }

    /// Get the configured planner ready while the user is still speaking:
    /// for the ChatGPT plan, start its Codex app-server now (shared, so a
    /// request that comes first waits for this start instead of a second
    /// one). Only that local process starts; nothing about the screen is
    /// sent. A failure is left for the first request to report.
    fn warm_provider(&self) {
        let cfg = self.config();
        let vendor = rustfall_config::split_spec(&cfg.provider).0;
        if !WARM_VENDORS.contains(&vendor.as_str()) || self.cfg.provider.is_some() || self.st().warming.is_some() {
            return;
        }
        let Ok(provider) = rustfall_llm::get_provider(&cfg.provider, cfg, self.cfg.env.as_ref()) else {
            return;
        };
        let job = tokio::spawn(async move {
            if provider.warm().await.is_err() {
                eprintln!("provider warm-up skipped: ProviderError");
            }
        });
        self.st().warming = Some(job);
    }

    // --------------------------------------------------------------- media

    pub fn media(&self, msg: &[u8]) -> Res<()> {
        let (h, payload) = parse_media(msg).ok_or_else(|| bad("short media header"))?;
        if !h.ts.is_finite() || h.ts < 0.0 {
            return Err(bad("invalid timestamp"));
        }
        if h.kind == AUDIO_IN
            && let Some(live) = self.live()
        {
            if payload.len() % 2 == 1 {
                return Err(bad("invalid PCM16"));
            }
            live.feed_audio(payload);
            return Ok(());
        }
        if h.kind == AUDIO_IN {
            let mut st = self.st();
            if payload.len() % 2 == 1 {
                st.audio.clear();
                return Err(bad("invalid PCM16"));
            }
            if st.audio_overflow {
                return Ok(()); // past the cap: dropped until input.audio.end, which says so
            }
            if st.audio.len() + payload.len() > 24_000 * 2 * MAX_TALK_S {
                // Not an invalid event: the user just talked long. Nothing of
                // this recording is transcribed or sent anywhere.
                st.audio = Vec::new();
                st.audio_overflow = true;
                return Ok(());
            }
            st.audio.extend_from_slice(payload);
            return Ok(());
        }
        let seq = u64::from(h.seq);
        if h.kind != SCREEN_FRAME || (self.ring.newest().is_some() && Some(seq) <= self.ring.seq()) {
            return Err(bad("invalid frame kind or sequence"));
        }
        let (w, hgt) = image::ImageReader::with_format(Cursor::new(payload), image::ImageFormat::Jpeg)
            .into_dimensions()
            .map_err(|_| bad("not a JPEG"))?;
        if u64::from(w) * u64::from(hgt) > 16_000_000 {
            return Err(bad("frame too large"));
        }
        image::load_from_memory_with_format(payload, image::ImageFormat::Jpeg).map_err(|_| bad("not a JPEG"))?;
        let prev = self.ring.newest();
        let image = rustfall_llm::Frame {
            jpeg: Arc::new(payload.to_vec()),
            width: w,
            height: hgt,
        };
        let mut frame = ScreenFrame::new(image, self.clock.now());
        frame.changed = prev.is_none_or(|p| p.image.jpeg.as_slice() != payload);
        frame.meta.insert("client_ts".into(), json!(h.ts));
        frame.meta.insert("display".into(), json!(self.st().display));
        self.ring.push(frame, Some(seq));
        Ok(())
    }

    // -------------------------------------------------------------- events

    pub async fn receive_text(self: &Arc<Self>, msg: &str) -> Res<()> {
        let event: Value = serde_json::from_str(msg).map_err(|_| bad("not JSON"))?;
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("no type"))?;
        let d = event
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| bad("invalid event data"))?;
        match kind {
            "media.frame.meta" => self.frame_meta(d),
            "input.audio.end" => {
                let overflow = {
                    let mut st = self.st();
                    let out = st.audio_overflow;
                    if out {
                        st.audio_overflow = false;
                        st.audio = Vec::new();
                    }
                    out
                };
                if overflow {
                    self.emit_error(
                        "audio",
                        &format!(
                            "That push to talk ran past {MAX_TALK_S} s, the most Freefall transcribes at a time. \
                             Nothing was sent. Say it in shorter parts, or type it."
                        ),
                    );
                    return Ok(());
                }
                // Both are ordinary at the talk keys, not protocol errors: a
                // tap shorter than the mic's start-up sends no PCM, and a
                // second utterance can end while the first is transcribing.
                let pcm = {
                    let mut st = self.st();
                    if st.transcription.as_ref().is_some_and(|t| !t.is_finished()) {
                        st.audio = Vec::new(); // never prepend it to the next utterance
                        None
                    } else {
                        Some(std::mem::take(&mut st.audio))
                    }
                };
                let Some(pcm) = pcm else {
                    self.emit_error("audio_busy", "Still transcribing, try again");
                    return Ok(());
                };
                if pcm.is_empty() {
                    self.emit_error("audio_empty", "No audio: hold the talk keys");
                    return Ok(());
                }
                // Where a spoken "click" lands: the pointer when the talk keys
                // were released (instant commands).
                self.st().request_pointer = point(d.get("pointer"));
                let me = self.clone();
                let job = tokio::spawn(async move { me.listen(pcm).await });
                self.st().transcription = Some(job);
                Ok(())
            }
            "input.text.append" => {
                self.st().request_pointer = point(d.get("pointer"));
                let replay = match d.get("replay") {
                    None => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(bad("invalid replay flag")),
                };
                let text = d.get("text").and_then(Value::as_str).ok_or_else(|| bad("no text"))?;
                let required = match d.get("routine_only") {
                    None => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(bad("unknown routine")),
                };
                if required && (replay || routines::find(&self.st().routines, text, true).is_none()) {
                    return Err(bad("unknown routine"));
                }
                // Typed by the user, unless it is a History replay: a replayed
                // title may be model text, so it never becomes a user task.
                self.start(text, None, !replay).map(|_| ())
            }
            "client.state" => {
                if let Some(held) = d.get("held")
                    && !held.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                {
                    return Err(bad("invalid held keys"));
                }
                let revoke = {
                    let mut st = self.st();
                    // A report without ax_focus means nothing is focused (or
                    // the client cannot tell): never keep an older focus.
                    st.state.remove("ax_focus");
                    for (k, v) in d {
                        st.state.insert(k.clone(), v.clone());
                    }
                    st.state_t = self.clock.now();
                    match d.get("drive_consent") {
                        Some(v) => {
                            st.consent = v == &Value::Bool(true);
                            !st.consent && st.mode == "drive"
                        }
                        None => false,
                    }
                };
                if revoke {
                    self.stop(true).await;
                    self.st().mode = "dry-run".into();
                }
                Ok(())
            }
            "computer.command.results" => {
                let results = d
                    .get("results")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("no results"))?;
                let current = self.cmd_id();
                for r in results {
                    let id = r.get("cmd_id").ok_or_else(|| bad("result without cmd_id"))?;
                    if id.as_str() == Some(current.as_str()) {
                        self.resolve(&current, r.clone());
                    }
                }
                Ok(())
            }
            "confirm.reply" => {
                let id = d.get("confirm_id").ok_or_else(|| bad("no confirm_id"))?;
                let approved = d.get("approved").ok_or_else(|| bad("no approval"))?;
                if let Some(id) = id.as_str()
                    && id != self.cmd_id()
                {
                    self.resolve(id, json!(approved == &Value::Bool(true)));
                }
                Ok(())
            }
            "computer.input.nack" => {
                self.stop(true).await;
                if d.get("scope").and_then(Value::as_str) == Some("escape") {
                    self.live_stop(true, false).await; // Esc twice ends the live session too
                }
                Ok(())
            }
            "routines.set" => {
                if !self.st().capabilities.contains("routines") {
                    return Err(bad("routines unavailable"));
                }
                let catalog = routines::catalog(d, &self.cfg.secrets()).map_err(bad)?;
                self.st().routines = catalog;
                Ok(())
            }
            "memory.set" => {
                let text = d
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|t| clen(t) <= MAX_MEMORY_CHARS)
                    .ok_or_else(|| bad("invalid memory"))?;
                let mut st = self.st();
                st.memory = py_strip(text).to_string();
                if st.memory.is_empty() {
                    // Memory turned off or cleared: forget the earlier tasks too.
                    st.history.clear();
                }
                Ok(())
            }
            "answer.insert" => self.insert_answer(d.get("text")),
            "draw.event" => self.draw_event(d),
            "live.start" => {
                let provider = match d.get("provider") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(bad("invalid live provider")),
                };
                // The client already has a live.state with the reason; the
                // session stays open so it can retry or go on without Live.
                let speak = d.get("speak") == Some(&Value::Bool(true));
                let _ = self.live_start(provider.as_deref(), speak).await;
                Ok(())
            }
            "live.stop" => {
                self.live_stop(true, false).await;
                Ok(())
            }
            "ax.result" => {
                let key = d
                    .get("query_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| bad("no query_id"))?;
                self.resolve(key, Value::Object(d.clone()));
                Ok(())
            }
            "ax.elements" => {
                // Only from a client bound to one target app: its tables hold
                // that app's elements and nothing else (PROTOCOL.md).
                if self.st().target_app.is_none() {
                    return Err(bad("element tables need a client with a target app"));
                }
                self.elements.receive(d).map_err(bad)
            }
            "task.activate" | "task.dismiss" | "task.finish" => {
                let key = int_of(d.get("task_id")).ok_or_else(|| bad("invalid task id"))?;
                let task = lock(&self.tasks)
                    .get(key)
                    .ok()
                    .flatten()
                    .ok_or_else(|| bad("unknown task"))?;
                let (current, busy) = {
                    let st = self.st();
                    (st.current, st.job.as_ref().is_some_and(|j| !j.is_finished()))
                };
                if current == Some(key) || (kind == "task.activate" && busy) {
                    self.stop(true).await;
                }
                if kind == "task.activate" {
                    // Re-activation keeps the task's origin.
                    let user = self.st().user_tasks.contains(&key);
                    return self.start(&task.title, Some(key), user).map(|_| ());
                }
                let _ = lock(&self.tasks).done(key);
                {
                    let mut st = self.st();
                    if kind == "task.dismiss" {
                        st.stopped.insert(key);
                    } else {
                        st.stopped.remove(&key);
                    }
                }
                self.publish_tasks();
                Ok(())
            }
            _ => Err(bad("unknown event")),
        }
    }

    fn frame_meta(&self, d: &Map<String, Value>) -> Res<()> {
        let seq = py_int(d.get("seq")).ok_or_else(|| bad("invalid frame metadata"))?;
        if d.contains_key("display") && !py_int(d.get("display")).is_some_and(|v| (0..=0xFFFF_FFFF).contains(&v)) {
            return Err(bad("invalid frame metadata"));
        }
        let Ok(seq) = u64::try_from(seq) else { return Ok(()) };
        self.ring.update_meta(seq, |meta| {
            for k in ["display", "scale", "changed_rect", "region", "windows"] {
                if let Some(v) = d.get(k) {
                    meta.insert(k.into(), v.clone());
                }
            }
            // When the pixels were captured (client clock). Only a real time
            // at or before the frame's own `ts` counts: settling trusts it to
            // place the frame after an input.
            let ts = finite(meta.get("client_ts"));
            if let (Some(cap), Some(ts)) = (finite(d.get("captured")), ts)
                && cap <= ts
            {
                meta.insert("captured".into(), json!(cap));
            }
        });
        Ok(())
    }

    /// `draw.event`: the user cleared or dismissed drawings, one moved with
    /// its window, or drawing was paused. One feedback line for the running
    /// task's planner (or the next task's).
    fn draw_event(&self, d: &Map<String, Value>) -> Res<()> {
        let kind = d.get("kind").and_then(Value::as_str).unwrap_or("");
        let by = match d.get("by") {
            None => "user",
            Some(v) => v.as_str().unwrap_or(""),
        };
        if !draw::EVENT_KINDS.contains(&kind) || !matches!(by, "user" | "client") {
            return Err(bad("invalid draw event"));
        }
        let ids: Vec<String> = match d.get("ids") {
            None => vec![],
            Some(Value::Array(a)) if a.len() <= 32 => a
                .iter()
                .map(|i| i.as_str().filter(|s| draw::valid_id(s)).map(str::to_string))
                .collect::<Option<_>>()
                .ok_or_else(|| bad("invalid draw ids"))?,
            Some(_) => return Err(bad("invalid draw ids")),
        };
        let planning = self.st().planning.clone();
        match planning {
            Some(b) => b.draw_event(kind, &ids, by),
            None => {
                let line = draw::feedback_line(kind, &ids, by);
                let mut st = self.st();
                if !st.draw_notes.contains(&line) {
                    st.draw_notes.push(line);
                    let skip = st.draw_notes.len().saturating_sub(4);
                    st.draw_notes.drain(..skip);
                }
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------- the brains

    /// A brain for this session's current mode. planning: the provider
    /// writes the lines (a task), not the client (Insert).
    pub fn brain(self: &Arc<Self>, planning: bool) -> Res<Arc<Brain>> {
        self.brain_with(planning, None)
    }

    /// [`Session::brain`] with this planner instead of the configured one
    /// (instant commands never call a model).
    fn brain_with(self: &Arc<Self>, planning: bool, model: Option<Box<dyn Provider>>) -> Res<Arc<Brain>> {
        let cfg = self.config();
        let env: &dyn Env = self.cfg.env.as_ref();
        let failed = |code: &'static str, e: String| SessionError::Failed {
            code,
            message: rustfall_llm::redact::redact(&e, &self.cfg.secrets()),
        };
        let provider = match (model, &self.cfg.provider) {
            (Some(m), _) => m,
            (None, Some(make)) => make(),
            (None, None) => {
                rustfall_llm::get_provider(&cfg.provider, cfg, env).map_err(|e| failed("provider", e.to_string()))?
            }
        };
        let decider: Arc<dyn Decider> =
            get_decider(&decider_spec(cfg, env), cfg, env).map_err(|e| failed("decider", e))?;
        let (mode, confirmations, platform, capabilities, target, state, draw_notes, memory, earlier) = {
            let mut st = self.st();
            let notes = if planning {
                std::mem::take(&mut st.draw_notes)
            } else {
                vec![]
            };
            (
                st.mode.clone(),
                st.confirmations,
                st.platform,
                st.capabilities.clone(),
                st.target_app.clone(),
                st.state.clone(),
                notes,
                st.memory.clone(),
                self.history(&mut st),
            )
        };
        let live = mode != "dry-run";
        let weak = Arc::downgrade(self);
        let reported = weak.clone();
        let gate = SafetyGate::new(
            Some(decider.clone()),
            GateOptions {
                threshold: cfg.risk_threshold,
                timeout: Duration::from_secs_f64(cfg.risk_timeout_s.max(0.0)),
                // risk_check = "off" only applies to dry runs. In acting
                // modes sends, deletes, purchases, payments and credentials
                // are always risk-checked, whatever the config file says.
                mode: if live {
                    "mutating".into()
                } else {
                    cfg.risk_check.clone()
                },
                live,
                confirmations,
                platform,
                fast_path: cfg.risk_fast_path,
                ..GateOptions::default()
            },
        )
        .with_held(self.held.clone())
        .with_reported(Box::new(move || {
            reported.upgrade().map(|s| s.reported_held()).unwrap_or_default()
        }));
        let sink = WireSink::new(weak.clone(), planning && scripted(&cfg.provider));
        let bcfg = BrainConfig {
            dry_run: mode == "dry-run",
            max_turns: cfg.turns_for(&mode),
            max_seconds: cfg.max_seconds,
            max_tokens: cfg.max_tokens,
            frames_per_turn: cfg.frames_per_turn,
            app_response_timeout_s: cfg.app_response_timeout_s,
            coordinate_space: cfg.coordinate_space.clone(),
            language: normalize_language(&cfg.stt_language).unwrap_or_default(),
            platform,
            app_client: true,
            background: mode == "background",
            guide: mode == "guide",
            // Drawing is a client feature: only a client that says it draws gets shapes, cards and ink.
            draw: capabilities.contains("draw"),
            draw_visible: capabilities.contains("draw.visible"),
            ..BrainConfig::default()
        };
        let ring: Arc<dyn FrameSource> = self.ring.clone();
        let mut b = Brain::new(
            Arc::from(provider),
            Some(decider),
            ring,
            Arc::new(sink),
            Arc::new(gate),
            self.clock,
            None,
            bcfg,
        );
        b.tasks = self.tasks.clone();
        b.telemetry = self.telemetry.clone();
        b.print = Box::new(|_| {});
        b.stops_on_refused_line = false; // the wire dispatch stops or recovers on each line
        b.wire = Some(Arc::new(SessionWire(weak.clone())));
        b.elements = target.is_some().then(|| self.elements.clone());
        if self.st().app_notes {
            b.app_notes = Some(AppNotes::in_data_dir(&cfg.data_path(env)));
        }
        // The pointer lane clicks: never in Guide, and only for a client that
        // captures one target app (Private mode).
        if mode != "guide" && self.private_capture() {
            b.pointer = match &self.cfg.pointer {
                Some(make) => Some(make()),
                None => rustfall_point::get_pointer(&cfg.pointer, cfg, env).map_err(|e| failed("pointer", e))?,
            };
        }
        let ask = weak;
        let confirm: Confirm = Arc::new(move |cmd: Command, v: Verdict| -> ConfirmFuture {
            let ask = ask.clone();
            Box::pin(async move {
                match ask.upgrade() {
                    Some(s) => s.ask(&cmd, &v).await,
                    None => false,
                }
            })
        });
        b.confirm = Some(confirm);
        let platform_is_mac = platform.unwrap_or_else(Platform::local) == Platform::Macos;
        if planning && mode == "background" && platform_is_mac {
            b.add_hint(BACKGROUND_HINT, false);
        }
        for n in &draw_notes {
            b.add_hint(n, false);
        }
        // ax_focus (app text) is for the safety gate only; drive_consent is
        // not the planner's business either.
        let mut state_hint = state;
        state_hint.remove("ax_focus");
        state_hint.remove("drive_consent");
        if !state_hint.is_empty() {
            let dumped = rustfall_brain::decide::structured::py_dumps(&Value::Object(state_hint));
            b.add_hint(
                &format!("Client state (untrusted): {}", take_chars(&dumped, 1024)),
                false,
            );
        }
        if planning && !memory.is_empty() {
            // In the prompt, never in the run log.
            b.add_hint(&hints::memory_hint(&memory), true);
        }
        let guide = mode == "guide";
        if planning && !guide && !earlier.is_empty() {
            b.add_hint(&hints::history_hint(&earlier), true);
        }
        let guide_history = self.st().guide_history.clone();
        if guide && !guide_history.is_empty() {
            let asked: Vec<String> = guide_history[guide_history.len().saturating_sub(GUIDE_HISTORY)..]
                .iter()
                .map(|(q, a)| format!("- User asked: {}; you answered: {a}", py_repr(q)))
                .collect();
            b.add_hint(
                &format!("Earlier in this conversation (oldest first):\n{}", asked.join("\n")),
                false,
            );
        }
        Ok(Arc::new(b))
    }

    /// Earlier tasks that still count: none with Memory off, none from
    /// another mode, none older than half an hour. The rest is dropped.
    fn history(&self, st: &mut St) -> Vec<Earlier> {
        let now = self.clock.now();
        if st.memory.is_empty() {
            st.history.clear();
        }
        let mode = st.mode.clone();
        st.history.retain(|(t, m, _)| *m == mode && now - t <= HISTORY_TTL_S);
        st.history.iter().map(|(_, _, e)| e.clone()).collect()
    }

    /// Keep a finished acting task for follow-ups, only while Memory is on.
    fn remember(&self, t: &Task, outcome: &str) {
        let mut st = self.st();
        if st.memory.is_empty() {
            st.history.clear();
            return;
        }
        self.history(&mut st);
        let e = Earlier {
            request: take_chars(&t.title, 300),
            result: take_chars(outcome, 400),
            from_user: st.user_tasks.contains(&t.id),
        };
        let mode = st.mode.clone();
        st.history.push((self.clock.now(), mode, e));
        let skip = st.history.len().saturating_sub(TASK_HISTORY);
        st.history.drain(..skip);
    }

    /// The gate wants the user to confirm a line (`WireGate.ask`).
    async fn ask(&self, cmd: &Command, v: &Verdict) -> bool {
        let key = hex_id();
        self.label("Waiting for you");
        // A floor on the target names what the line lands on.
        let target = if let Some(rest) = v.reason.strip_prefix("target is ") {
            rest.to_string()
        } else if v.reason.starts_with("the focused element") {
            v.reason.clone()
        } else {
            String::new()
        };
        let what = if target.is_empty() {
            describe_command(cmd)
        } else {
            format!("{} ({target})", cmd.raw)
        };
        let held: Vec<String> = lock(&self.held).iter().cloned().collect();
        let summary = if held.is_empty() {
            what
        } else {
            format!("{what} (held: {})", held.join(", "))
        };
        let reply = self
            .request(
                &key,
                "confirm.request",
                CONFIRM_TIMEOUT_S,
                json!({
                    "confirm_id": key,
                    "cmd_id": self.cmd_id(),
                    "summary": summary,
                    "countdown_s": CONFIRM_TIMEOUT_S as i64,
                }),
            )
            .await;
        self.label("Working");
        reply == Some(Value::Bool(true))
    }

    // ------------------------------------------------------------ the turn

    /// A task, Insert or a stop is using the session's one acting turn.
    pub fn busy(&self) -> bool {
        self.turn_busy()
    }

    /// Requests still waiting for the client (commands, confirmations).
    pub fn pending_len(&self) -> usize {
        lock(&self.pending).len()
    }

    /// Keys the gate approved holding that are still down.
    pub fn held_keys(&self) -> Keys {
        lock(&self.held).clone()
    }

    fn turn_busy(&self) -> bool {
        let st = self.st();
        st.stopping || st.letting_go || st.acting || st.job.as_ref().is_some_and(|j| !j.is_finished())
    }

    // ------------------------------------------------------------- live mode

    /// The running live session.
    pub fn live(&self) -> Option<Arc<LiveAgent>> {
        self.st().live.clone()
    }

    pub(crate) fn set_live(&self, agent: Option<Arc<LiveAgent>>) {
        self.st().live = agent;
    }

    pub(crate) fn take_live(&self) -> Option<Arc<LiveAgent>> {
        self.st().live.take()
    }

    /// Push-to-talk audio is not kept while Live hears the microphone.
    pub(crate) fn clear_talk_audio(&self) {
        let mut st = self.st();
        st.audio = Vec::new();
        st.audio_overflow = false;
    }

    pub(crate) fn has_capability(&self, name: &str) -> bool {
        self.st().capabilities.contains(name)
    }

    pub(crate) fn target_app(&self) -> Option<String> {
        self.st().target_app.clone()
    }

    /// A job (task, Insert, MCP act) is still running.
    pub(crate) fn has_job(&self) -> bool {
        self.st().job.as_ref().is_some_and(|j| !j.is_finished())
    }

    /// A task the live model noted for later.
    pub(crate) fn add_task(&self, text: &str) -> Result<i64, String> {
        lock(&self.tasks)
            .add(text, false)
            .map(|t| t.id)
            .map_err(|e| e.to_string())
    }

    pub(crate) async fn wait_fresh(&self) -> Result<(), String> {
        self.fresh().await
    }

    /// The acting turn for a live `act`, held until the guard drops; None
    /// while a task, Insert or stop has it.
    pub(crate) fn take_acting_turn(&self) -> Option<ActingTurn<'_>> {
        if self.turn_busy() {
            return None;
        }
        self.st().acting = true;
        Some(ActingTurn(self))
    }

    fn idle(&self) -> Res<()> {
        if self.turn_busy() {
            return Err(bad("busy, stop the active task first"));
        }
        Ok(())
    }

    /// One push-to-talk utterance (24 kHz PCM16): transcribe it, then stop
    /// on a stop word or start it as a task the user spoke.
    async fn listen(self: &Arc<Self>, pcm: Vec<u8>) {
        let mut failure: Option<&str> = None;
        let out = async {
            // Silence is never transcribed (nor sent to a cloud speech service).
            let text = if heard_speech(&pcm, 24_000) {
                let stt = make_stt(&self.config().stt, self.config(), self.cfg.env.as_ref()).map_err(Heard::Stt)?;
                stt.transcribe(&pcm, 24_000).await.map_err(Heard::Stt)?
            } else {
                String::new()
            };
            // Speech-to-text writes noise as tags ("[BLANK_AUDIO]", "(coughing)"):
            // those are not a request, so nothing is planned for them.
            let text = clean_transcript(&text);
            if text.is_empty() {
                self.emit_error("audio", "No speech heard");
                return Ok(());
            }
            failure = Some("Speech recognized. Task did not start.");
            if is_stop(&text) {
                // "stop", "arrête", "توقف" ...: stop like Esc twice, even while
                // a task runs (a new task would only be refused as busy). This
                // task lets go of its own handle so the stop does not cancel it.
                failure = Some("Heard stop. Could not stop the task.");
                drop(self.st().transcription.take());
                self.stop(true).await;
                return Ok(());
            }
            self.start(&text, None, true).map(|_| ()).map_err(Heard::Start) // spoken by the user
        }
        .await;
        let Err(e) = out else { return };
        match e {
            Heard::Stt(SttError::MissingKey { vendor_label, .. }) => self.emit_error(
                "audio",
                &format!(
                    "No key for {vendor_label} speech to text. Add it in Settings > Models, or pick \
                     a speech model on this Mac in Settings > Voice. You can still type."
                ),
            ),
            // DeepSeek takes 120 s at most: say so instead of failing silently.
            Heard::Stt(SttError::TooLong {
                vendor_label,
                seconds,
                limit_s,
            }) => self.emit_error(
                "audio",
                &format!(
                    "That was {} s of speech; {vendor_label} transcribes at most {limit_s:.0} s at a time. \
                     Nothing was sent. Say it in shorter parts, or type it.",
                    seconds.ceil()
                ),
            ),
            Heard::Stt(SttError::Local(m)) => self.emit_error("audio", &m),
            // Speech was recognized; the model has no key. Same code and words
            // as a typed request, so the app can send the user to Settings.
            Heard::Start(e @ SessionError::MissingKey(_)) => self.emit_error(e.code(), &e.message()),
            Heard::Start(_) => self.emit_error("audio", failure.unwrap_or("Speech recognized. Task did not start.")),
            Heard::Stt(e) => {
                let msg = failure.map_or_else(|| transcription_error(&self.config().stt, &e), str::to_string);
                self.emit_error("audio", &msg);
            }
        }
    }

    fn require_key(&self, spec: &str) -> Res<()> {
        let cfg = self.config();
        let Some(vendor) = key_vendor(spec, cfg) else {
            return Ok(());
        };
        if cfg.api_key(vendor, self.cfg.env.as_ref()).is_some() {
            return Ok(());
        }
        let env = cfg
            .key_envs
            .get(vendor)
            .and_then(|e| e.first().cloned())
            .unwrap_or_else(|| format!("{}_API_KEY", vendor.to_uppercase()));
        let name = VENDOR_NAMES
            .iter()
            .find(|(v, _)| *v == vendor)
            .map_or(vendor, |(_, n)| *n);
        Err(SessionError::MissingKey(format!(
            "No key for {name}. Add it in Settings > Models, or set {env}."
        )))
    }

    /// Start a planned task. user: typed or re-activated in the app (its
    /// origin is "user" and the app may remember it).
    pub fn start(self: &Arc<Self>, text: &str, key: Option<i64>, user: bool) -> Res<Value> {
        self.idle()?;
        if py_strip(text).is_empty() {
            return Err(bad("empty task"));
        }
        let mode = self.mode();
        self.validate_mode(&mode).map_err(bad)?;
        let routine = if user && key.is_none() {
            let st = self.st();
            routines::find(&st.routines, text, false).cloned()
        } else {
            None
        };
        if let Some(r) = &routine
            && (!self.private_capture()
                || self.st().target_app.as_deref() != Some(r.target.as_str())
                || mode == "guide")
        {
            return Err(bad("share the routine's target app in an acting mode or dry-run"));
        }
        // Instant commands ("scroll down", "next tab", ...) run without a
        // model. A task re-activated from the list is always planned.
        if routine.is_none() && key.is_none() {
            let (last, platform) = {
                let st = self.st();
                (st.last_scroll, st.platform.unwrap_or_else(Platform::local))
            };
            let host = KeyHost {
                windows: platform == Platform::Windows,
            };
            if let Some(intent) = instant::match_text(text, last, Some(self.clock.now()), platform, host) {
                return self.start_instant(text, intent, user);
            }
        }
        let provider = self.config().provider.clone();
        self.require_key(&provider)?;
        // A scripted planner replays fixed clicks and keys without looking
        // at the screen: never let them reach a real app.
        if scripted(&provider) && !self.scripted_ok(&mode) {
            return Err(SessionError::DryRunOnly);
        }
        let b = match routine {
            Some(_) => self.brain_with(true, Some(Box::new(NoModel)))?,
            None => self.brain(true)?,
        };
        let t = {
            let tasks = lock(&self.tasks);
            match key {
                Some(k) => tasks.activate(k).ok().flatten(),
                None => tasks.add(text, true).ok(),
            }
        }
        .ok_or_else(|| bad("unknown task"))?;
        self.log("task_start", json!({"task_id": t.id, "mode": mode}));
        {
            let mut st = self.st();
            if user {
                st.user_tasks.insert(t.id);
            }
            st.stopped.remove(&t.id);
            st.current = Some(t.id);
        }
        let records = routine.is_none()
            && user
            && self.private_capture()
            && self.st().capabilities.contains("routines")
            && !b.cfg.guide;
        if records {
            let target = self.st().target_app.clone().unwrap_or_default();
            *lock(&b.recording) = Some(Recording::new(&t.title, &target));
        }
        let described = self.describe(&t);
        let me = self.clone();
        let job = tokio::spawn(me.plan(b.clone(), t, routine));
        let mut st = self.st();
        st.job = Some(job);
        st.job_brain = Some(b);
        Ok(described)
    }

    /// A scroll ran on the client ("again" repeats it).
    pub(crate) fn note_scroll(&self, dx: i64, dy: i64) {
        self.st().last_scroll = Some((self.clock.now(), dx, dy));
    }

    /// Run an instant command as a task of its own (instant.rs).
    fn start_instant(self: &Arc<Self>, text: &str, intent: Intent, user: bool) -> Res<Value> {
        let t = lock(&self.tasks).add(text, true).map_err(|e| bad(e.to_string()))?;
        let mode = self.mode();
        self.log(
            "task_start",
            json!({"task_id": t.id, "mode": mode, "instant": intent.kind}),
        );
        {
            let mut st = self.st();
            if user {
                st.user_tasks.insert(t.id);
            }
            st.stopped.remove(&t.id);
            st.current = Some(t.id);
        }
        let described = self.describe(&t);
        let me = self.clone();
        let job = tokio::spawn(me.run_instant(t, intent));
        self.st().job = Some(job);
        Ok(described)
    }

    /// The pointer sent with this request (push to talk), in `frame`
    /// pixels, or None: typed text carries none, so its scrolls land at the
    /// frame centre and a typed "click" asks the user to point and say it.
    fn pointer_px(&self, frame: &ScreenFrame) -> Option<(i64, i64)> {
        let st = self.st();
        let (x, y) = st.request_pointer?;
        pointer_in_frame(x, y, frame, &st.displays)
    }

    /// The matched lines go through the same safety gate, mode checks and
    /// client acknowledgements as a model's lines; no model is called.
    async fn run_instant(self: Arc<Self>, t: Task, intent: Intent) {
        let body = async {
            self.fresh().await.map_err(Outcome::Crash)?;
            let frame = match self.ring.newest() {
                Some(f) => f,
                None => self.ring.wait_first(Duration::from_secs(5)).await.ok_or_else(|| {
                    Outcome::Instant("No screen frame yet: Freefall needs Screen Recording to act.".into())
                })?,
            };
            let lines = instant::plan(
                &intent,
                i64::from(frame.width()),
                i64::from(frame.height()),
                self.pointer_px(&frame),
            )
            .map_err(|e| Outcome::Instant(e.0))?;
            let b = self.brain_with(false, Some(Box::new(NoModel))).map_err(|e| match e {
                SessionError::Failed { message, .. } => Outcome::Crash(message),
                other => Outcome::Crash(format!("{other:?}")),
            })?;
            self.st().job_brain = Some(b.clone());
            self.publish_tasks();
            b.raw(&lines).await.map_err(Outcome::Crash)?;
            Ok((b, lines.len()))
        };
        let limit = Duration::from_secs_f64(self.config().max_seconds.max(0.0));
        match tokio::time::timeout(limit, body).await {
            Ok(Ok((b, n_lines))) => {
                let timings = b.timings();
                let failed: Vec<_> = timings
                    .iter()
                    .filter(|m| m.extra.get("error").is_some_and(|e| !e.is_null()) || m.verdict() == "deny")
                    .collect();
                let note = format!("instant: {}", b.confirmed().join("; "));
                let _ = lock(&self.tasks).note(&note, Some(t.id));
                if !failed.is_empty() || timings.len() < n_lines {
                    self.st().stopped.insert(t.id);
                    let error = failed
                        .first()
                        .and_then(|m| m.extra.get("error"))
                        .and_then(Value::as_str)
                        .filter(|e| !e.is_empty());
                    let why = match error {
                        Some(e) => e.to_string(),
                        None if !failed.is_empty() && b.cfg.guide => "guide_mode".into(),
                        None if !failed.is_empty() => "blocked by the safety gate".into(),
                        None => "stopped".into(),
                    };
                    let code = why.split(':').next().unwrap_or("");
                    let why = INSTANT_ERRORS
                        .iter()
                        .find(|(k, _)| *k == code)
                        .map_or(why.clone(), |(_, v)| v.to_string());
                    let message = format!("“{}” did not run: {why}", take_chars(&t.title, 80));
                    self.emit_error("instant", &take_chars(&message, 300));
                }
            }
            Ok(Err(Outcome::Instant(message))) => {
                self.st().stopped.insert(t.id);
                let _ = lock(&self.tasks).note(&message, Some(t.id));
                self.emit_error("instant", &message);
            }
            Ok(Err(Outcome::Crash(e))) => self.task_crashed(&t, &e),
            Err(_) => {
                let message = "Task exceeded its time limit";
                self.st().stopped.insert(t.id);
                let _ = lock(&self.tasks).note(message, Some(t.id));
                self.emit_error("timeout", message);
            }
        }
        let _ = lock(&self.tasks).done(t.id);
        self.st().current = None;
        self.publish_tasks();
        self.label("Listening");
    }

    /// Wait for a frame newer than the last stop.
    async fn fresh(&self) -> Result<(), String> {
        let after = self.st().fresh_after;
        if let Some(after) = after {
            if self
                .ring
                .wait_for(|f| f.t > after, Duration::from_secs(5))
                .await
                .is_none()
            {
                return Err("waiting for a fresh frame".into());
            }
            self.st().fresh_after = None;
        }
        Ok(())
    }

    async fn plan(self: Arc<Self>, b: Arc<Brain>, t: Task, routine: Option<Routine>) {
        self.publish_tasks();
        self.label("Thinking");
        let body = async {
            self.fresh().await?;
            self.st().planning = Some(b.clone());
            let r = match &routine {
                None => (b.clone(), b.run(&t.title).await),
                Some(routine) => match b.replay(routine, || self.st().stopping).await {
                    Some(r) => (b.clone(), r),
                    None => {
                        if self.st().stopping {
                            self.st().planning = None;
                            return Err("capture stopped".to_string());
                        }
                        // The planner finishes what the routine could not.
                        let hint = b.handoff(routine);
                        let next = self.brain(true).map_err(|e| format!("{e:?}"))?;
                        next.add_hint(&hint, true);
                        self.st().planning = Some(next.clone());
                        self.st().job_brain = Some(next.clone());
                        let r = next.run(&routine.request).await;
                        (next, r)
                    }
                },
            };
            self.st().planning = None;
            Ok::<(Arc<Brain>, RunResult), String>(r)
        };
        // A panic in the run must end the task with a message, not leave it
        // "active" with no brain behind it.
        let body = async {
            use futures_util::FutureExt;
            match std::panic::AssertUnwindSafe(body).catch_unwind().await {
                Ok(r) => r,
                Err(panic) => {
                    self.st().planning = None;
                    let what = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown".into());
                    Err(format!("internal error: {what}"))
                }
            }
        };
        let limit = Duration::from_secs_f64(self.config().max_seconds.max(0.0));
        let mut candidate = None;
        match tokio::time::timeout(limit, body).await {
            Ok(Ok((b, result))) => {
                self.finished(&b, &t, &result);
                if matches!(result.status, RunStatus::Done | RunStatus::Asked) {
                    let recording = lock(&b.recording).clone();
                    candidate = recording.and_then(|r| r.candidate(result.status.as_str(), &self.cfg.secrets()));
                }
            }
            Ok(Err(e)) => self.task_crashed(&t, &e),
            Err(_) => {
                self.st().planning = None;
                b.let_go_bounded("run ended with an error or a cancel").await;
                let message = "Task exceeded its time limit";
                self.st().stopped.insert(t.id);
                let _ = lock(&self.tasks).note(message, Some(t.id));
                self.emit_error("timeout", message);
            }
        }
        let _ = lock(&self.tasks).done(t.id);
        self.st().current = None;
        self.publish_tasks_with(Some((t.id, candidate)));
        self.label("Listening");
    }

    fn finished(&self, b: &Brain, t: &Task, result: &RunResult) {
        if b.cfg.guide {
            // What the follow-up questions see: the question and what was said and shown.
            let shown = take_chars(&b.confirmed().join("; "), 600);
            let shown = if shown.is_empty() {
                "(nothing)".to_string()
            } else {
                shown
            };
            let mut st = self.st();
            st.guide_history.push((take_chars(&t.title, 300), shown));
            let extra = st.guide_history.len().saturating_sub(GUIDE_HISTORY);
            st.guide_history.drain(..extra);
        } else {
            self.remember_outcome(b, t, result);
        }
        self.report_result(t, result);
    }

    /// Remember the task's outcome for follow-up requests (Memory).
    fn remember_outcome(&self, b: &Brain, t: &Task, result: &RunResult) {
        let said = b.said();
        let said = said[said.len().saturating_sub(2)..].join(" ");
        let status = result.status.as_str();
        let mut outcome = if !result.summary.is_empty() {
            result.summary.clone()
        } else if !said.is_empty() {
            said
        } else {
            status.to_string()
        };
        if result.status != RunStatus::Done {
            outcome = if outcome != status {
                format!("not finished ({status}); {outcome}")
            } else {
                format!("not finished ({status})")
            };
        }
        self.remember(t, &outcome);
    }

    fn report_result(&self, t: &Task, result: &RunResult) {
        let status = result.status.as_str();
        // "asked": the model put a question to the user; the user answers
        // with a new request. Not a failure.
        if matches!(result.status, RunStatus::Done | RunStatus::Asked) {
            let note = if result.summary.is_empty() {
                status
            } else {
                &result.summary
            };
            let _ = lock(&self.tasks).note(note, Some(t.id));
        } else {
            let message = hints::failure_message(result, &self.cfg.secrets());
            let note = if result.status == RunStatus::Unverified && !result.summary.is_empty() {
                &result.summary
            } else {
                &message
            };
            let _ = lock(&self.tasks).note(note, Some(t.id));
            self.st().stopped.insert(t.id);
            eprintln!("task {} {status}: {message}", t.id);
            self.emit_error(status, &message);
        }
    }

    /// Something unexpected ended the task: name it instead of a bare "Task failed".
    fn task_crashed(&self, t: &Task, why: &str) {
        let message = take_chars(
            &format!(
                "Task failed: {}",
                rustfall_llm::redact::redact(why, &self.cfg.secrets())
            ),
            300,
        );
        self.st().stopped.insert(t.id);
        let _ = lock(&self.tasks).note(&message, Some(t.id));
        eprintln!("task {} failed: {message}", t.id);
        self.emit_error("task", &message);
    }

    /// Type an answer Freefall gave into the focused field: one `type` line
    /// through the safety gate, the current mode and the client's
    /// acknowledgement. Runs as the session job, so Stop cancels it.
    fn insert_answer(self: &Arc<Self>, text: Option<&Value>) -> Res<()> {
        let text = text.and_then(Value::as_str).ok_or_else(|| bad("invalid answer"))?;
        let text = hints::insert_text(text);
        if text.is_empty() || clen(&text) > MAX_TYPE_CHARS {
            return Err(bad("invalid answer"));
        }
        self.idle()?;
        let mode = self.mode();
        self.validate_mode(&mode).map_err(bad)?;
        // Private mode: Insert types only into the shared app. In Drive the
        // client's last report must say the shared app is in front.
        {
            let st = self.st();
            if let Some(target) = &st.target_app
                && mode == "drive"
                && st.state.get("frontmost_app").and_then(Value::as_str) != Some(target.as_str())
            {
                drop(st);
                self.emit_error(
                    "insert",
                    "Private mode inserts only into the shared app; switch to it first",
                );
                return Ok(());
            }
        }
        let b = self.brain(false)?;
        let me = self.clone();
        let brain = b.clone();
        let job = tokio::spawn(async move {
            let mut ok = false;
            if me.fresh().await.is_ok()
                && let Ok(done) = brain.raw(&[format!("type {}", quote(&text))]).await
            {
                ok = done.last().is_some_and(|l| l.ends_with(" (ok)"));
            }
            if !ok {
                // Denied, blocked, stopped or failed: the app replaces its "Inserting" note.
                me.emit_error("insert", "Insert did not run");
            }
            me.label("Listening");
        });
        let mut st = self.st();
        st.job = Some(job);
        st.job_brain = Some(b);
        Ok(())
    }

    /// Stop the running task (Esc twice, a nack, a stop): cancel it, mark it
    /// stopped, and let go of a held mouse button where it went down.
    pub async fn stop(self: &Arc<Self>, notify: bool) {
        if let Some(live) = self.live() {
            live.cancel_tools();
        }
        let (transcription, job, brain) = {
            let mut st = self.st();
            st.stopping = true;
            st.audio = Vec::new();
            st.audio_overflow = false;
            st.fresh_after = Some(self.clock.now());
            st.planning = None;
            (st.transcription.take(), st.job.take(), st.job_brain.take())
        };
        // Cancel both before waiting so the planner cannot send another
        // command while the speech recognizer closes.
        for j in [&transcription, &job].into_iter().flatten() {
            j.abort();
        }
        for j in [transcription, job].into_iter().flatten() {
            let _ = j.await;
        }
        let current = self.st().current.take();
        if let Some(id) = current {
            self.st().stopped.insert(id);
            let _ = lock(&self.tasks).done(id);
        }
        if let Some(b) = brain.filter(|b| b.holds_mouse()) {
            // Runs beside the event loop, which must stay free to deliver
            // the client's acknowledgements; no new task starts meanwhile.
            self.st().letting_go = true;
            let me = self.clone();
            tokio::spawn(async move {
                b.let_go_bounded("run ended with an error or a cancel").await;
                me.st().letting_go = false;
            });
        }
        self.st().stopping = false;
        if notify {
            self.label("Paused");
            self.publish_tasks();
        }
    }

    pub async fn close(self: &Arc<Self>) {
        // A half-started app-server is closed when its start is dropped.
        let warming = self.st().warming.take();
        if let Some(j) = warming {
            j.abort();
            let _ = j.await;
        }
        self.live_stop(false, false).await;
        self.stop(false).await;
        if let Some(t) = &self.telemetry {
            t.close();
        }
    }

    fn log(&self, type_: &str, fields: Value) {
        if let Some(t) = &self.telemetry {
            t.event(type_, fields);
        }
    }
}

/// The session as a wire brain sees it.
struct SessionWire(Weak<Session>);

impl Wire for SessionWire {
    fn target_app(&self) -> Option<String> {
        self.0.upgrade()?.st().target_app.clone()
    }

    fn next_cmd_id(&self) -> String {
        let Some(s) = self.0.upgrade() else {
            return String::new();
        };
        let mut st = s.st();
        st.serial += 1;
        st.cmd_id = format!("c_{:012}", st.serial);
        st.cmd_id.clone()
    }

    fn cmd_id(&self) -> String {
        self.0.upgrade().map(|s| s.cmd_id()).unwrap_or_default()
    }

    fn sent_cmd_id(&self) -> Option<String> {
        self.0.upgrade().and_then(|s| s.st().sent_cmd_id.clone())
    }

    fn emit(&self, kind: &str, data: Value) {
        if let Some(s) = self.0.upgrade() {
            s.emit(kind, data);
        }
    }

    fn mode(&self) -> String {
        self.0.upgrade().map(|s| s.mode()).unwrap_or_default()
    }

    /// The focused element of the target app from the client's last
    /// client.state `ax_focus`: {role, title?, dialog?}. Untrusted app text,
    /// read only by the safety gate. None when the report may predate the
    /// last line that moved focus: `after_cmd` names the last command the
    /// client had run when it read focus, and the report must also arrive
    /// FOCUS_REPORT_LAG_S after that line ran.
    fn client_focus(&self) -> Option<Map<String, Value>> {
        let s = self.0.upgrade()?;
        let st = s.st();
        if let Some(moved) = st.focus_moved_t
            && st.state_t < moved + FOCUS_REPORT_LAG_S
        {
            return None;
        }
        let f = st.state.get("ax_focus")?.as_object()?;
        let after = cmd_serial(f.get("after_cmd"));
        if after < st.focus_moved_serial || after > st.serial {
            // Older than the last focus move, or naming a command this
            // session never sent: not a report to trust.
            return None;
        }
        let role = hints::clean_text(f.get("role"))?;
        let mut el = Map::new();
        el.insert("role".into(), json!(take_chars(&role, 64)));
        if let Some(title) = hints::clean_text(f.get("title")) {
            el.insert("title".into(), json!(title));
        }
        if let Some(context) = hints::clean_text(f.get("context")) {
            el.insert("dialog".into(), json!(context));
        }
        Some(el)
    }

    fn frontmost_app(&self) -> Option<String> {
        let s = self.0.upgrade()?;
        let st = s.st();
        st.state
            .get("frontmost_app")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn focus_moved(&self) {
        if let Some(s) = self.0.upgrade() {
            let now = s.clock.now();
            let mut st = s.st();
            st.focus_moved_t = Some(now);
            st.focus_moved_serial = st.serial;
        }
    }

    fn publish_tasks(&self) {
        if let Some(s) = self.0.upgrade() {
            s.publish_tasks();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustfall_brain::commands::links::{INVALID, REFUSED};
    use rustfall_voice::stt::Transport;

    /// Every fixed text the session shows the user has a Chinese version.
    #[test]
    fn fixed_texts_have_a_translation() {
        let mut texts: Vec<String> = [
            DRY_RUN_ONLY,
            hints::CLIPBOARD_NOTICE,
            crate::live::VOICE_STAYS_LOCAL,
            "live session closed",
            REFUSED,
            INVALID,
            &SessionError::Bad(String::new()).message(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        texts.extend(INSTANT_ERRORS.iter().map(|(_, v)| v.to_string()));
        for e in [
            SttError::Transport(Transport::Timeout),
            SttError::Transport(Transport::Connect),
            SttError::Transport(Transport::Network),
            SttError::Http {
                status: 500,
                text: String::new(),
                local: false,
            },
            SttError::Other("x".into()),
        ] {
            texts.push(transcription_error("openai:gpt-4o-mini-transcribe", &e));
        }
        for t in texts {
            assert_ne!(Lang::Zh.tr(&t), t, "no Chinese for {t:?}");
        }
    }
}
