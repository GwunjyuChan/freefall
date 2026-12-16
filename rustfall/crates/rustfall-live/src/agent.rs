//! The always-on live session (live/agent.py): one realtime model hears the
//! user and watches the screen; its function calls become Freefall lines.
//!
//! ```text
//! mic PCM ──────────────┐
//! screen frames (≤fps) ─┼─> LiveBackend
//!                       │        │ tool calls          │ transcripts, audio
//!                       │        v                     v
//!                       │  act / find / check / say / draw / task -> client
//!                       │    │      │      │                 └─ delegate -> planner
//!                       │    │      │      └─ Decider
//!                       │    │      └─ Resolver: AX tree -> choice -> grounder
//!                       │    └─ LiveHost::live_act -> safety gate -> computer.commands
//! ```

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use image::{GrayImage, ImageFormat, imageops::FilterType};
use rustfall_brain::commands::keys::KeyHost;
use rustfall_brain::commands::text::{py_repr, take_chars};
use rustfall_brain::commands::{Bounds, POINTER, Parsed, alias, draw, parse_line};
use rustfall_brain::decide::{DecideInput, Decider, Kind, Question};
use rustfall_brain::screen::{FrameRing, FrameSource, ScreenFrame};
use rustfall_llm::pyre::{Flags, PyRegex};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::base::{BoxFut, LiveBackend, LiveEvent, ToolSpec, Usage, VOICE_THRESHOLD, voiced};
use crate::resolve::{Found, Resolver};

/// The system prompt of the live model.
pub fn live_prompt() -> String {
    let (machine, mod_key) = if cfg!(windows) {
        ("Windows PC", "ctrl")
    } else {
        ("Mac", "cmd")
    };
    format!(
        r#"You are Freefall, a voice and screen assistant on the user's {machine}. You hear the user live and see their screen as a video (about one frame per second; the newest frame is the current screen).

Act with tools as soon as the request is clear, even mid-sentence; harmless steps need no permission. Keep spoken replies to a few words and never read out coordinates.

Tools:
- act(lines): run Freefall command lines in order, one per item:
    click @"target"    double @"target"    move @"target"    scroll @"target" 0 5
    type "text"        press enter         press {mod_key}+a       wait 300
  @"target" is a short description of a visible element ("search field", "Search button", "second result"); Freefall locates it. A ref from find (@t1) also works. Never write pixel coordinates.
  To fill a field: click @"the field", then type "text", then press enter if it should submit.
- find(target): check whether an element exists and where; returns a ref like t1.
- check(question): yes/no question about the current screen, answered by a fast verifier. Use it to confirm an outcome instead of guessing.
- say(text): show a short message on screen (for things the user must read).
- draw(lines): draw on the user's screen to show where, never acting, one line per item:
    circle @"target" 30    step 1 @"target" "Type here"    label @"target" "This one"    arrow 40 40 @"target"
    answer "a written answer with details"    clear
  @"target" becomes the target's centre. Drawings fade after a few seconds; Esc clears them.
- task(op, text): op "delegate" hands long or multi-app jobs to the planner (it works while you keep talking; you get a note when it ends), "add" notes a task for later, "status" lists tasks, "stop" stops the delegated job.

If a tool fails, fix it or tell the user in a few words. If the user corrects you, follow the correction. Spelled letters ("J E V") mean that exact word."#
    )
}

fn lines_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "lines": {"type": "array", "items": {"type": "string"}, "description": "One command per item."}
        },
        "required": ["lines"],
    })
}

/// The live model's tools.
pub fn tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "act",
            description: "Run Freefall command lines in order (click @\"target\", type \"text\", press KEY, scroll, wait). Use @\"description\" or a find ref instead of coordinates.",
            parameters: lines_schema(),
        },
        ToolSpec {
            name: "find",
            description: "Locate a visible UI element by description. Returns a ref (t1, t2...) for act, or found=false.",
            parameters: json!({"type": "object", "properties": {"target": {"type": "string"}}, "required": ["target"]}),
        },
        ToolSpec {
            name: "check",
            description: "Ask a fast verifier a yes/no question about the current screen, e.g. 'Does the result list show Jev?'.",
            parameters: json!({"type": "object", "properties": {"question": {"type": "string"}}, "required": ["question"]}),
        },
        ToolSpec {
            name: "say",
            description: "Show a short message to the user on screen.",
            parameters: json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}),
        },
        ToolSpec {
            name: "draw",
            description: "Draw on the user's screen to show where (circle, arrow, step badge, label, answer card, clear). Never acts. Use @\"description\" for a place.",
            parameters: {
                let mut s = lines_schema();
                s["properties"]["lines"]["description"] = json!("One draw line per item.");
                s
            },
        },
        ToolSpec {
            name: "task",
            description: "Task list and delegation. op: delegate (planner runs a long job in the background), add, status, stop.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": {"type": "string", "enum": ["delegate", "add", "status", "stop"]},
                    "text": {"type": "string"},
                },
                "required": ["op"],
            }),
        },
    ]
}

static VERB: LazyLock<PyRegex> =
    LazyLock::new(|| PyRegex::new(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?([A-Za-z_]+)\b", Flags::default()));
static REF: LazyLock<PyRegex> = LazyLock::new(|| {
    PyRegex::new(
        r#"(?:(?<=^)|(?<=[\s(,]))@(?:"([^"]+)"|'([^']+)'|(t\d+)\b)"#,
        Flags::default(),
    )
});
/// How far a raw point may be from a found target and still count as it.
pub const RAW_TOLERANCE_PX: i64 = 16;

/// Lines whose @"target" / @tN become coordinates: pointer actions, and
/// Guide's `point` (it shows a place, never acts), whose target is only the
/// word right after it.
fn ref_verb(verb: &str) -> bool {
    POINTER.contains(&verb) || verb == "point"
}

/// One @-reference in a line: byte span, description or ref name.
struct RefMatch {
    start: usize,
    end: usize,
    desc: Option<String>,
    name: Option<String>,
}

fn refs_in(text: &str) -> Vec<RefMatch> {
    REF.inner()
        .captures_iter(text)
        .filter_map(Result::ok)
        .map(|c| {
            let m = c.get(0).expect("group 0");
            RefMatch {
                start: m.start(),
                end: m.end(),
                desc: c.get(1).or_else(|| c.get(2)).map(|g| g.as_str().to_string()),
                name: c.get(3).map(|g| g.as_str().to_string()),
            }
        })
        .collect()
}

/// Outcome words that mean the line did not run. They also appear inside text
/// the user asked to type, so only the outcome is inspected, never the command.
const ACT_FAIL: &[&str] = &["denied", "error", "skipped", "busy", "refused"];

/// Whether the quote at `i` is escaped: an odd run of backslashes before it.
fn escaped(text: &[char], i: usize) -> bool {
    text[..i].iter().rev().take_while(|c| **c == '\\').count() % 2 == 1
}

/// The text inside the last balanced parenthesis group at the end of
/// `text`, or None. Parentheses inside double-quoted text do not count.
fn trailing_group(text: &str) -> Option<String> {
    if !text.ends_with(')') {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut depth, mut quoted) = (0i64, false);
    for i in (0..chars.len()).rev() {
        let c = chars[i];
        if c == '"' && !escaped(&chars, i) {
            quoted = !quoted;
        } else if quoted {
            continue;
        } else if c == ')' {
            depth += 1;
        } else if c == '(' {
            depth -= 1;
            if depth == 0 {
                return Some(chars[i + 1..chars.len() - 1].iter().collect());
            }
        }
    }
    None
}

/// True when one `act` result says that line did not run.
///
/// A result is either a bare outcome (`busy: ...`, `denied: ...`) or a
/// command plus the outcome the brain appends (`type "busy" (ok)`,
/// `click 1 2 (denied: risk 1.00 (not confirmed))`).
pub fn act_failed(status: &str) -> bool {
    let text = rustfall_brain::commands::text::py_strip(status);
    if text.is_empty() || text == "no result" {
        return true;
    }
    // Only the brain's own trailing group counts: a reason can quote an
    // element name such as button "Send (ok)", which must never read as ok.
    let outcome = trailing_group(text);
    let known = |o: &str| ACT_FAIL.iter().any(|w| o.starts_with(w)) || o.starts_with("ok") || o.starts_with("pointer ");
    let Some(outcome) = outcome.filter(|o| known(o)) else {
        // No outcome group the brain wrote: fail closed.
        return !text.ends_with("(ok)");
    };
    if outcome.starts_with("ok") {
        return false;
    }
    if outcome.starts_with("pointer ") {
        let parts: Vec<&str> = outcome.split_whitespace().collect();
        let kind = parts.get(1).map_or("", |k| k.trim_end_matches(','));
        return !matches!(kind, "done" | "pressed");
    }
    ACT_FAIL.iter().any(|w| outcome.starts_with(w))
}

/// A frame shrunk for change detection, with the size it came from.
#[derive(Clone)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    gray: GrayImage,
}

pub const THUMB_W: u32 = 160;

impl Thumb {
    pub fn of(img: &image::DynamicImage) -> Thumb {
        let (w, h) = (img.width().max(1), img.height().max(1));
        let th = ((f64::from(h) * f64::from(THUMB_W) / f64::from(w)).round() as u32).max(1);
        let gray = image::imageops::resize(&img.to_luma8(), THUMB_W, th, FilterType::CatmullRom);
        Thumb {
            width: w,
            height: h,
            gray,
        }
    }
}

/// (changed fraction 0..1, bounding box in `cur` pixels) between frames.
pub fn diff_box(prev: Option<&Thumb>, cur: &Thumb, threshold: u8) -> (f64, Option<(u32, u32, u32, u32)>) {
    let Some(prev) = prev.filter(|p| p.width == cur.width && p.height == cur.height) else {
        return (1.0, Some((0, 0, cur.width, cur.height)));
    };
    let (w, h) = cur.gray.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in cur.gray.enumerate_pixels() {
        if p.0[0].abs_diff(prev.gray.get_pixel(x, y).0[0]) > threshold {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
        }
    }
    if x0 == u32::MAX {
        return (0.0, None);
    }
    let sx = f64::from(cur.width) / f64::from(w);
    let sy = f64::from(cur.height) / f64::from(h);
    let full = (
        (f64::from(x0) * sx) as u32,
        (f64::from(y0) * sy) as u32,
        (f64::from(x1) * sx) as u32 + 1,
        (f64::from(y1) * sy) as u32 + 1,
    );
    let frac = f64::from((x1 - x0) * (y1 - y0)) / f64::from(w * h);
    (frac, Some(full))
}

/// What the agent needs from the session that runs it.
pub trait LiveHost: Send + Sync {
    fn emit(&self, kind: &str, data: Value);
    /// The model's voice to the client (media kind 3, PCM16 24 kHz).
    fn emit_voice(&self, pcm: &[u8]);
    /// Session clock seconds.
    fn now(&self) -> f64;
    fn ring(&self) -> Arc<FrameRing>;
    /// Lines through the session's safety gate and mode, one acting turn.
    fn live_act(&self, lines: Vec<String>) -> BoxFut<'_, Vec<String>>;
    /// Start a planner task the live model wrote (never a user task).
    fn delegate(&self, text: &str) -> Result<Value, String>;
    /// Wait until the session's job has ended.
    fn wait_idle(&self) -> BoxFut<'_, ()>;
    fn task(&self, id: i64) -> Option<Value>;
    fn add_task(&self, text: &str) -> Result<i64, String>;
    fn task_list(&self) -> Vec<Value>;
    fn stop(&self) -> BoxFut<'_, ()>;
    /// The provider closed the session of agent `id`.
    fn live_closed(&self, id: u64) -> BoxFut<'_, ()>;
}

/// Frame pacing: the backend's max fps while the user speaks or the agent
/// acts, one frame per `idle_gap_s` otherwise.
#[derive(Clone, Copy, Debug)]
pub struct Pacing {
    pub crop_below: f64,
    pub keepalive_s: f64,
    pub idle_gap_s: f64,
    pub busy_hold_s: f64,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            crop_below: 0.3,
            keepalive_s: 60.0,
            idle_gap_s: 3.0,
            busy_hold_s: 4.0,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ToolCallRecord {
    pub t: f64,
    pub done_t: f64,
    pub name: String,
    pub args: Map<String, Value>,
    pub ok: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LiveMetrics {
    pub started_t: f64,
    pub frames_sent: u64,
    pub frames_skipped: u64,
    pub crops_sent: u64,
    pub audio_s: f64,
    pub tool_calls: Vec<ToolCallRecord>,
    pub usage: Usage,
    pub decisions: u64,
    pub interrupts: u64,
    pub errors: Vec<String>,
    pub speech_events: Vec<(f64, bool)>,
}

#[derive(Default)]
struct AgentState {
    last_voice_t: f64,
    last_tool_t: f64,
    last_act_t: Option<f64>,
    agent_text: String,
    user_text: String,
    refs: Vec<(String, Found)>,
    trace: Vec<Value>,
    metrics: LiveMetrics,
    /// In-flight tool calls by call id (a provider can withdraw them).
    calls: HashMap<String, AbortHandle>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct LiveAgent {
    pub id: u64,
    host: Arc<dyn LiveHost>,
    pub backend: Arc<dyn LiveBackend>,
    pub resolver: Arc<Resolver>,
    decider: Option<Arc<dyn Decider>>,
    /// Spoken replies are opt-in: the model's voice goes to the client only
    /// when it asked for it (live.start speak: true); transcripts always do.
    pub speak: bool,
    pub pacing: Pacing,
    st: Mutex<AgentState>,
    act_lock: tokio::sync::Mutex<()>,
    /// Bumped by a stop: running tools answer "stopped by the user".
    stop_tx: watch::Sender<u64>,
    /// Tools and delegate watchers running now (frames go fast meanwhile).
    running: AtomicUsize,
    loops: Mutex<Vec<JoinHandle<()>>>,
    audio_tx: mpsc::Sender<Vec<u8>>,
    audio_rx: Mutex<Option<mpsc::Receiver<Vec<u8>>>>,
    closed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn last_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Counts a running tool or watcher; the count drops even when it is aborted.
struct Running<'a>(&'a AtomicUsize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The `lines` argument: a list of strings, or one string of lines.
fn arg_lines(args: &Map<String, Value>) -> Result<Vec<String>, String> {
    match args.get("lines") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(s.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "lines must be strings".to_string())
            })
            .collect(),
        Some(_) => Err("lines must be a list of strings".into()),
    }
}

fn arg_str(args: &Map<String, Value>, k: &str, default: &str) -> Result<String, String> {
    match args.get(k) {
        None => Ok(default.into()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(format!("{k} must be a string")),
    }
}

impl LiveAgent {
    pub fn new(
        host: Arc<dyn LiveHost>,
        backend: Arc<dyn LiveBackend>,
        resolver: Arc<Resolver>,
        decider: Option<Arc<dyn Decider>>,
        speak: bool,
    ) -> Arc<Self> {
        let (audio_tx, audio_rx) = mpsc::channel(500);
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            host,
            backend,
            resolver,
            decider,
            speak,
            pacing: Pacing::default(),
            st: Mutex::new(AgentState {
                last_voice_t: -1e9,
                last_tool_t: -1e9,
                ..AgentState::default()
            }),
            act_lock: tokio::sync::Mutex::new(()),
            stop_tx: watch::channel(0).0,
            running: AtomicUsize::new(0),
            loops: Mutex::new(Vec::new()),
            audio_tx,
            audio_rx: Mutex::new(Some(audio_rx)),
            closed: AtomicBool::new(false),
        })
    }

    // ------------------------------------------------------------ lifecycle

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        self.backend.connect(&live_prompt(), &tools()).await?;
        lock(&self.st).metrics.started_t = self.host.now();
        let events = self.backend.events().ok_or("the live backend has no event stream")?;
        let audio = lock(&self.audio_rx).take().ok_or("the live session already started")?;
        let loops = vec![
            tokio::spawn(self.clone().pump_events(events)),
            tokio::spawn(self.clone().pump_frames()),
            tokio::spawn(self.clone().pump_audio(audio)),
        ];
        *lock(&self.loops) = loops;
        Ok(())
    }

    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.cancel_tools();
        let loops = std::mem::take(&mut *lock(&self.loops));
        for l in &loops {
            l.abort();
        }
        for l in loops {
            let _ = l.await;
        }
        self.backend.close().await;
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// A stop: running tools answer "stopped by the user", watchers end.
    pub fn cancel_tools(&self) {
        self.stop_tx.send_modify(|g| *g += 1);
    }

    /// Client mic PCM16 24 kHz. Never blocks; dropped when the queue is full.
    pub fn feed_audio(&self, pcm: &[u8]) {
        let _ = self.audio_tx.try_send(pcm.to_vec());
    }

    pub fn metrics(&self) -> LiveMetrics {
        lock(&self.st).metrics.clone()
    }

    pub fn trace(&self) -> Vec<Value> {
        lock(&self.st).trace.clone()
    }

    pub fn agent_text(&self) -> String {
        lock(&self.st).agent_text.clone()
    }

    /// Mark the user as speaking now (frame pacing).
    pub fn heard_voice(&self) {
        lock(&self.st).last_voice_t = self.host.now();
    }

    // ---------------------------------------------------------------- pumps

    async fn pump_audio(self: Arc<Self>, mut rx: mpsc::Receiver<Vec<u8>>) {
        while let Some(pcm) = rx.recv().await {
            {
                let mut st = lock(&self.st);
                st.metrics.audio_s += pcm.len() as f64 / 2.0 / 24000.0;
                if voiced(&pcm, VOICE_THRESHOLD) {
                    st.last_voice_t = self.host.now();
                }
            }
            if let Err(e) = self.backend.send_audio(&pcm, 24000).await {
                lock(&self.st)
                    .metrics
                    .errors
                    .push(take_chars(&format!("audio: {e}"), 200));
            }
        }
    }

    /// Seconds between frames right now.
    pub fn frame_gap(&self) -> f64 {
        let now = self.host.now();
        let busy = {
            let st = lock(&self.st);
            now - st.last_voice_t < 1.0 || now - st.last_tool_t < self.pacing.busy_hold_s
        } || self.running.load(Ordering::SeqCst) > 0;
        let fast = 1.0 / self.backend.max_fps().max(0.05);
        if busy { fast } else { fast.max(self.pacing.idle_gap_s) }
    }

    /// Change-gated frames at <= the backend's fps (paced by activity);
    /// crops of small changes for backends that bill each image separately.
    async fn pump_frames(self: Arc<Self>) {
        let ring = self.host.ring();
        let (mut last_seq, mut last_sent, mut prev): (u64, Option<Instant>, Option<Thumb>) = (0, None, None);
        loop {
            let after = last_seq;
            let f = ring.wait_for(|f| f.seq > after, Duration::from_secs(5)).await;
            if f.is_none() {
                let newest = ring.newest();
                if let Some(n) = newest
                    && prev.is_some()
                    && self.backend.idle_s() > self.pacing.keepalive_s
                {
                    let _ = self.backend.send_frame(&n, "").await; // keeps the idle timer away
                }
                continue;
            }
            // Wait out the gap, but wake early when the user starts talking.
            loop {
                let since = last_sent.map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64());
                let wait = self.frame_gap() - since;
                if wait <= 0.0 {
                    break;
                }
                tokio::time::sleep(Duration::from_secs_f64(wait.min(0.1))).await;
            }
            let Some(f) = ring.newest() else { continue };
            last_seq = f.seq;
            let Ok(img) = image::load_from_memory_with_format(&f.image.jpeg, ImageFormat::Jpeg) else {
                continue;
            };
            let thumb = Thumb::of(&img);
            let (frac, b) = diff_box(prev.as_ref(), &thumb, 24);
            let Some(b) = b else {
                lock(&self.st).metrics.frames_skipped += 1;
                continue;
            };
            let crop = self.backend.prefers_crops() && prev.is_some() && frac < self.pacing.crop_below;
            let (send, note) = if crop {
                lock(&self.st).metrics.crops_sent += 1;
                crop_frame(&f, &img, b)
            } else {
                (ScreenFrame::clone(&f), String::new())
            };
            if let Ok(true) = self.backend.send_frame(&send, &note).await {
                lock(&self.st).metrics.frames_sent += 1;
                last_sent = Some(Instant::now());
                prev = Some(thumb);
            }
        }
    }

    async fn pump_events(self: Arc<Self>, mut events: mpsc::UnboundedReceiver<LiveEvent>) {
        while let Some(ev) = events.recv().await {
            if ev == LiveEvent::Closed {
                // Ends the session from beside this loop, which close() stops.
                let (host, id) = (self.host.clone(), self.id);
                tokio::spawn(async move { host.live_closed(id).await });
                return;
            }
            self.on_event(ev);
        }
    }

    /// One provider event: transcripts and activity go to the client, tool
    /// calls start (each beside the others).
    pub fn on_event(self: &Arc<Self>, ev: LiveEvent) {
        let host = &self.host;
        let now = host.now();
        match ev {
            LiveEvent::ToolCall { call_id, name, args } => {
                self.running.fetch_add(1, Ordering::SeqCst);
                let me = self.clone();
                let id = call_id.clone();
                let handle = tokio::spawn(async move {
                    let _running = Running(&me.running);
                    me.run_tool(&call_id, &name, args).await;
                    lock(&me.st).calls.remove(&call_id);
                });
                if !id.is_empty() {
                    lock(&self.st).calls.insert(id, handle.abort_handle());
                }
            }
            LiveEvent::ToolCancel(ids) => {
                // Withdrawn calls end without a reply.
                let mut st = lock(&self.st);
                for id in ids {
                    if let Some(h) = st.calls.remove(&id) {
                        h.abort();
                    }
                }
            }
            LiveEvent::TranscriptIn { text, final_ } => {
                let user = {
                    let mut st = lock(&self.st);
                    st.user_text = if final_ { text } else { st.user_text.clone() + &text };
                    let entry = json!({"t": round3(now), "user": last_chars(&st.user_text, 200)});
                    st.trace.push(entry);
                    last_chars(&st.user_text, 400)
                };
                host.emit(
                    "live.transcript",
                    json!({"role": "user", "text": user, "final": final_}),
                );
            }
            LiveEvent::TranscriptOut(text) => {
                let agent = {
                    let mut st = lock(&self.st);
                    st.agent_text.push_str(&text);
                    last_chars(&st.agent_text, 400)
                };
                host.emit(
                    "live.transcript",
                    json!({"role": "agent", "text": agent, "final": false}),
                );
            }
            LiveEvent::AudioOut(pcm) => {
                if self.speak {
                    host.emit_voice(&pcm);
                }
            }
            LiveEvent::Activity(active) => {
                {
                    let mut st = lock(&self.st);
                    st.metrics.speech_events.push((now, active));
                    st.trace
                        .push(json!({"t": round3(now), "vad": if active { "start" } else { "end" }}));
                    if active {
                        st.user_text.clear();
                    }
                }
                host.emit("live.activity", json!({"who": "user", "active": active}));
            }
            LiveEvent::Interrupted => {
                // Discard the partial reply before either turn_complete or the next reply arrives.
                {
                    let mut st = lock(&self.st);
                    st.agent_text.clear();
                    st.metrics.interrupts += 1;
                }
                host.emit(
                    "live.activity",
                    json!({"who": "agent", "active": false, "interrupted": true}),
                );
            }
            LiveEvent::TurnComplete => {
                let text = std::mem::take(&mut lock(&self.st).agent_text);
                if !text.trim().is_empty() {
                    lock(&self.st)
                        .trace
                        .push(json!({"t": round3(now), "agent": last_chars(&text, 200)}));
                    host.emit(
                        "live.transcript",
                        json!({"role": "agent", "text": last_chars(&text, 400), "final": true}),
                    );
                }
            }
            LiveEvent::Usage(u) => lock(&self.st).metrics.usage.add(&u),
            LiveEvent::Error(e) => lock(&self.st).metrics.errors.push(take_chars(&e, 200)),
            LiveEvent::Closed => {}
        }
    }

    // ---------------------------------------------------------------- tools

    async fn run_tool(self: &Arc<Self>, call_id: &str, name: &str, args: Map<String, Value>) {
        let t0 = self.host.now();
        lock(&self.st).last_tool_t = t0;
        let mut stop = self.stop_tx.subscribe();
        stop.borrow_and_update();
        let result = tokio::select! {
            r = self.handle(name, &args) => r,
            _ = stop.changed() => {
                let result = json!({"ok": false, "error": "stopped by the user"});
                self.reply(call_id, name, &result).await;
                return;
            }
        };
        let done = self.host.now();
        {
            let mut st = lock(&self.st);
            st.last_tool_t = done;
            st.metrics.tool_calls.push(ToolCallRecord {
                t: t0,
                done_t: done,
                name: name.to_string(),
                args: args.clone(),
                ok: result.get("ok").and_then(Value::as_bool).unwrap_or(true),
            });
            st.trace.push(json!({
                "t": round3(t0),
                "ms": ((done - t0) * 1000.0).round(),
                "tool": name,
                "args": args,
                "result": result,
            }));
        }
        self.reply(call_id, name, &result).await;
    }

    async fn reply(&self, call_id: &str, name: &str, result: &Value) {
        if let Err(e) = self.backend.send_tool_result(call_id, name, result).await {
            lock(&self.st)
                .metrics
                .errors
                .push(take_chars(&format!("tool reply: {e}"), 200));
        }
    }

    /// One tool call's result.
    pub async fn handle(self: &Arc<Self>, name: &str, args: &Map<String, Value>) -> Value {
        let allowed: &[&str] = match name {
            "act" | "draw" => &["lines"],
            "find" => &["target"],
            "check" => &["question"],
            "say" => &["text"],
            "task" => &["op", "text"],
            _ => return json!({"ok": false, "error": format!("unknown tool {name}")}),
        };
        if let Some(k) = args.keys().find(|k| !allowed.contains(&k.as_str())) {
            return json!({"ok": false, "error": format!("bad arguments: {name}() got an unexpected keyword argument {}", py_repr(k))});
        }
        let out = match name {
            "act" => match arg_lines(args) {
                Ok(l) => self.tool_act(l).await,
                Err(e) => Err(e),
            },
            "draw" => match arg_lines(args) {
                Ok(l) => self.tool_draw(l).await,
                Err(e) => Err(e),
            },
            "find" => match arg_str(args, "target", "") {
                Ok(t) => Ok(self.tool_find(&t).await),
                Err(e) => Err(e),
            },
            "check" => match arg_str(args, "question", "") {
                Ok(q) => self.tool_check(&q).await,
                Err(e) => Err(e),
            },
            "say" => match arg_str(args, "text", "") {
                Ok(t) => Ok(self.tool_say(&t)),
                Err(e) => Err(e),
            },
            _ => match (arg_str(args, "op", "status"), arg_str(args, "text", "")) {
                (Ok(op), Ok(text)) => Ok(self.tool_task(&op, &text).await),
                (Err(e), _) | (_, Err(e)) => Err(e),
            },
        };
        out.unwrap_or_else(|e| json!({"ok": false, "error": take_chars(&format!("bad arguments: {e}"), 200)}))
    }

    fn add_ref(&self, f: Found) -> String {
        let mut st = lock(&self.st);
        let key = format!("t{}", st.refs.len() + 1);
        st.refs.push((key.clone(), f));
        key
    }

    fn get_ref(&self, key: &str) -> Option<Found> {
        lock(&self.st)
            .refs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, f)| f.clone())
    }

    pub async fn tool_find(&self, target: &str) -> Value {
        let Some(f) = self.resolver.find(target, Duration::from_millis(600)).await else {
            return json!({"ok": true, "found": false, "target": target});
        };
        self.host.emit(
            "ink.draw",
            json!({
                "shape": "circle",
                "params": {"x": f.x - 14, "y": f.y - 14, "w": 28, "h": 28},
                "color": "#4285ff",
                "ttl_ms": 900,
            }),
        );
        let (label, via) = (f.label.clone(), f.via.clone());
        let r = self.add_ref(f);
        json!({"ok": true, "found": true, "ref": r, "label": label, "via": via})
    }

    fn parse(&self, line: &str) -> Option<Parsed> {
        let frame = self.host.ring().newest();
        let b = Bounds {
            width: frame.as_ref().map(|f| i64::from(f.width())),
            height: frame.as_ref().map(|f| i64::from(f.height())),
        };
        parse_line(line, b, 0, None, KeyHost::local())
    }

    /// Replace @"target" / @tN with coordinates: the line, or why not.
    pub async fn resolve_line(&self, line: &str) -> Result<String, String> {
        let verb_m = VERB.inner().captures(line).ok().flatten();
        let verb = verb_m.as_ref().map_or(String::new(), |c| alias(&c[1].to_lowercase()));
        let mut resolved = line.to_string();
        let refs = refs_in(line);
        if ref_verb(&verb) && !refs.is_empty() {
            let verb_end = verb_m.as_ref().and_then(|c| c.get(0)).map_or(0, |m| m.end());
            let rest = &line[verb_end..];
            let target_at = line.len() - rest.trim_start_matches(char::is_whitespace).len();
            let mut out = String::new();
            let mut pos = 0;
            for m in refs {
                if verb == "point" && m.start != target_at {
                    continue;
                }
                out.push_str(&line[pos..m.start]);
                let f = match (&m.desc, &m.name) {
                    (Some(desc), _) => {
                        let Some(f) = self.resolver.find(desc, Duration::from_millis(1500)).await else {
                            return Err(format!("could not find {} on screen", py_repr(desc)));
                        };
                        self.add_ref(f.clone());
                        f
                    }
                    (None, Some(name)) => self.get_ref(name).ok_or_else(|| format!("unknown ref {name}"))?,
                    (None, None) => continue,
                };
                out.push_str(&format!("{} {}", f.x, f.y));
                pos = m.end;
            }
            out.push_str(&line[pos..]);
            resolved = out;
        }
        let p = match self.parse(&resolved) {
            Some(Parsed::Rejected(r)) => return Err(format!("bad line {}: {}", py_repr(line), r.reason)),
            None => return Err(format!("not a command: {}", py_repr(line))),
            Some(Parsed::Command(c)) => c,
        };
        if POINTER.contains(&p.verb.as_str()) {
            let pts = if p.verb == "drag" {
                vec![(p.int("x1"), p.int("y1")), (p.int("x2"), p.int("y2"))]
            } else {
                vec![(p.int("x"), p.int("y"))]
            };
            let refs: Vec<Found> = lock(&self.st).refs.iter().map(|(_, f)| f.clone()).collect();
            for (x, y) in pts {
                let near = refs
                    .iter()
                    .any(|f| (f.x - x).abs() <= RAW_TOLERANCE_PX && (f.y - y).abs() <= RAW_TOLERANCE_PX);
                if !near {
                    return Err(format!(
                        "{}: use @\"description\" or a find ref, not raw coordinates",
                        py_repr(line)
                    ));
                }
            }
        }
        Ok(resolved)
    }

    pub async fn tool_act(&self, lines: Vec<String>) -> Result<Value, String> {
        if lines.is_empty() {
            return Ok(json!({"ok": false, "error": "no lines"}));
        }
        let mut done: Vec<String> = Vec::new();
        let _turn = self.act_lock.lock().await;
        for line in lines.iter().take(12) {
            let resolved = match self.resolve_line(rustfall_brain::commands::text::py_strip(line)).await {
                Ok(r) => r,
                Err(e) => return Ok(json!({"ok": false, "done": done, "error": e})),
            };
            let out = self.host.live_act(vec![resolved]).await;
            let status = out.last().cloned().unwrap_or_else(|| "no result".into());
            done.push(status.clone());
            lock(&self.st).last_act_t = Some(self.host.now());
            if act_failed(&status) {
                return Ok(json!({"ok": false, "done": done, "error": status}));
            }
        }
        Ok(json!({"ok": true, "done": done}))
    }

    /// Draw lines only, through the same path as act: the brain's draw
    /// limits, the client's checks. @"target" becomes its centre.
    pub async fn tool_draw(&self, lines: Vec<String>) -> Result<Value, String> {
        if lines.is_empty() {
            return Ok(json!({"ok": false, "error": "no lines"}));
        }
        let mut ready = Vec::new();
        for line in lines.iter().take(12) {
            let mut line = rustfall_brain::commands::text::py_strip(line).to_string();
            while let Some(m) = refs_in(&line).into_iter().next() {
                let f = match (&m.desc, &m.name) {
                    (Some(desc), _) => {
                        let f = self.resolver.find(desc, Duration::from_millis(1500)).await;
                        if let Some(f) = &f {
                            self.add_ref(f.clone());
                        }
                        f
                    }
                    (None, Some(name)) => self.get_ref(name),
                    (None, None) => None,
                };
                let Some(f) = f else {
                    let what = m.desc.or(m.name).unwrap_or_default();
                    return Ok(json!({"ok": false, "error": format!("could not find {} on screen", py_repr(&what))}));
                };
                line = format!("{}{} {}{}", &line[..m.start], f.x, f.y, &line[m.end..]);
            }
            match self.parse(&line) {
                Some(Parsed::Command(c)) if draw::ALL_DRAW_VERBS.contains(&c.verb.as_str()) => ready.push(c.raw),
                other => {
                    let reason = match other {
                        Some(Parsed::Rejected(r)) => r.reason,
                        _ => "not a draw line".into(),
                    };
                    return Ok(json!({"ok": false, "error": format!("{}: {reason}", py_repr(&line))}));
                }
            }
        }
        let out = {
            let _turn = self.act_lock.lock().await;
            self.host.live_act(ready).await
        };
        let ok = !out
            .iter()
            .any(|o| o.contains("denied") || o.contains("error") || o.contains("not drawn"));
        Ok(json!({"ok": ok, "done": out}))
    }

    pub async fn tool_check(&self, question: &str) -> Result<Value, String> {
        let ring = self.host.ring();
        let last_act = lock(&self.st).last_act_t;
        if let Some(t) = last_act {
            // Look at a frame taken after the last action.
            ring.wait_for(|f| f.t > t + 0.15, Duration::from_millis(1200)).await;
        }
        let Some(frame) = ring.newest() else {
            return Ok(json!({"ok": false, "error": "no screen frame"}));
        };
        let Some(decider) = &self.decider else {
            return Ok(json!({"ok": false, "error": "no verifier"}));
        };
        let q = Question {
            name: "check".into(),
            kind: Kind::Predicate,
            instructions: if question.is_empty() {
                "Is the task done?".into()
            } else {
                question.into()
            },
            options: None,
            levels: None,
        };
        let images = [frame.image.clone()];
        let input = DecideInput {
            text: "",
            images: &images,
            state: None,
        };
        let answers =
            match tokio::time::timeout(Duration::from_secs(8), decider.decide(std::slice::from_ref(&q), input)).await {
                Err(_) => return Ok(json!({"ok": false, "error": "TimeoutError: the verifier took over 8 s"})),
                Ok(Err(e)) => return Ok(json!({"ok": false, "error": take_chars(&e.to_string(), 200)})),
                Ok(Ok(a)) => a,
            };
        lock(&self.st).metrics.decisions += 1;
        let Some(p) = answers.first().and_then(|a| a.probability) else {
            return Ok(json!({"ok": false, "error": "no answer"}));
        };
        Ok(json!({
            "ok": true,
            "answer": if p >= 0.5 { "yes" } else { "no" },
            "probability": (p * 100.0).round() / 100.0,
        }))
    }

    pub fn tool_say(&self, text: &str) -> Value {
        self.host.emit("say", json!({"text": take_chars(text, 300)}));
        json!({"ok": true})
    }

    pub async fn tool_task(self: &Arc<Self>, op: &str, text: &str) -> Value {
        match op {
            "delegate" => {
                if text.trim().is_empty() {
                    return json!({"ok": false, "error": "delegate needs text"});
                }
                // The live model wrote this text: never a user task for memory.
                let t = match self.host.delegate(text) {
                    Ok(t) => t,
                    Err(e) => return json!({"ok": false, "error": e}),
                };
                let id = t["task_id"].as_i64().unwrap_or(0);
                self.running.fetch_add(1, Ordering::SeqCst);
                let me = self.clone();
                tokio::spawn(async move {
                    let _running = Running(&me.running);
                    let mut stop = me.stop_tx.subscribe();
                    stop.borrow_and_update();
                    tokio::select! {
                        () = me.watch_delegate(id) => {}
                        _ = stop.changed() => {}
                    }
                });
                json!({
                    "ok": true,
                    "task_id": t["task_id"],
                    "state": t["state"],
                    "note": "the planner is working; you will get a note when it ends",
                })
            }
            "add" => match self.host.add_task(text) {
                Ok(id) => json!({"ok": true, "task_id": id}),
                Err(e) => json!({"ok": false, "error": e}),
            },
            "stop" => {
                self.host.stop().await;
                json!({"ok": true})
            }
            _ => {
                let list = self.host.task_list();
                let skip = list.len().saturating_sub(8);
                json!({"ok": true, "tasks": list[skip..]})
            }
        }
    }

    async fn watch_delegate(&self, id: i64) {
        self.host.wait_idle().await;
        let d = self.host.task(id).unwrap_or_else(|| json!({}));
        let note = d["notes"]
            .as_array()
            .and_then(|n| n.last())
            .and_then(Value::as_str)
            .unwrap_or("");
        let state = d["state"].as_str().unwrap_or("");
        let text = take_chars(
            &format!("[Freefall note] Delegated task #{id} ended ({state}): {note}"),
            500,
        );
        if let Err(e) = self.backend.send_text(&text).await {
            lock(&self.st)
                .metrics
                .errors
                .push(take_chars(&format!("note: {e}"), 200));
        }
    }
}

/// The changed region of a frame as its own JPEG, and the note that says
/// where it sits.
fn crop_frame(f: &ScreenFrame, img: &image::DynamicImage, b: (u32, u32, u32, u32)) -> (ScreenFrame, String) {
    let pad = 24;
    let (w, h) = (img.width(), img.height());
    let (x0, y0) = (b.0.saturating_sub(pad), b.1.saturating_sub(pad));
    let (x1, y1) = ((b.2 + pad).min(w), (b.3 + pad).min(h));
    let (cw, ch) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
    let crop = img.crop_imm(x0, y0, cw, ch).to_rgb8();
    let mut jpeg = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), 75);
    if crop.write_with_encoder(enc).is_err() {
        return (f.clone(), String::new());
    }
    let note = format!(
        "Screen update: only the region x={x0} y={y0} w={cw} h={ch} of the {w}x{h} screen changed; this image is that region."
    );
    let mut out = f.clone();
    out.image = rustfall_llm::Frame {
        jpeg: Arc::new(jpeg),
        width: cw,
        height: ch,
    };
    out.meta.insert("crop".into(), json!([x0, y0, cw, ch]));
    (out, note)
}
