//! Gemini Live backend (live/gemini.py + providers/gemini_live.py), default
//! model gemini-4-live.
//!
//! Audio and video go in through `realtimeInput`, function calls come back as
//! `toolCall` and are answered with `toolResponse`. Frames are capped at
//! 1 fps; context window compression keeps the session going past the
//! 2-minute audio+video cap, and session resumption carries it across the
//! 10-minute socket cap, `goAway` and dropped sockets.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use rustfall_brain::screen::ScreenFrame;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

use crate::base::{BoxFut, LiveBackend, LiveEvent, ToolSpec, Usage, resample_pcm16};
use crate::ws::{self, Link, WsStream, count, first_truthy, py_str, truthy};

pub const DEFAULT_MODEL: &str = "gemini-4-live";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const MAX_VIDEO_FPS: f64 = 1.0;
/// Resumption handles live 2 hours.
pub const RESUMPTION_HANDLE_TTL: Duration = Duration::from_secs(2 * 60 * 60);
const AUDIO_RATE: u32 = 16_000;

/// The `BidiGenerateContent` WebSocket URL for a Gemini REST base URL.
pub fn build_ws_url(base_url: &str) -> String {
    let base = if base_url.is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url
    };
    let (scheme, rest) = base.split_once("://").unwrap_or(("", base));
    let (netloc, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    if matches!(scheme, "ws" | "wss") && path.contains("BidiGenerateContent") {
        return base.to_string();
    }
    let ws = if matches!(scheme, "http" | "ws") { "ws" } else { "wss" };
    let host = if netloc.is_empty() {
        "generativelanguage.googleapis.com"
    } else {
        netloc
    };
    let first = path.split('/').find(|s| !s.is_empty());
    let version = first.filter(|s| s.starts_with('v')).unwrap_or("v1beta");
    format!("{ws}://{host}/ws/google.ai.generativelanguage.{version}.GenerativeService.BidiGenerateContent")
}

/// A Gemini Live session's settings (LiveSessionConfig).
#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub response_modalities: Vec<String>,
    pub output_audio_transcription: bool,
    pub input_audio_transcription: bool,
    pub max_fps: f64,
    pub enable_context_compression: bool,
    pub compression_trigger_tokens: Option<u64>,
    pub compression_target_tokens: Option<u64>,
    pub enable_session_resumption: bool,
    pub activity_handling: String,
    pub disable_automatic_vad: bool,
    pub silence_duration_ms: Option<u64>,
    pub prefix_padding_ms: Option<u64>,
    pub turn_coverage: Option<String>,
    pub media_resolution: Option<String>,
    pub thinking_level: Option<String>,
    pub proactive_video: bool,
    pub recv_timeout: Duration,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            response_modalities: vec!["AUDIO".into()],
            output_audio_transcription: true,
            input_audio_transcription: false,
            max_fps: MAX_VIDEO_FPS,
            enable_context_compression: true,
            compression_trigger_tokens: None,
            compression_target_tokens: None,
            enable_session_resumption: true,
            activity_handling: "START_OF_ACTIVITY_INTERRUPTS".into(),
            disable_automatic_vad: false,
            silence_duration_ms: None,
            prefix_padding_ms: None,
            turn_coverage: None,
            media_resolution: None,
            thinking_level: None,
            proactive_video: false,
            recv_timeout: Duration::from_secs(60),
        }
    }
}

impl SessionConfig {
    /// What the Live backend asks for: the user's words transcribed,
    /// `silence_ms` ends an utterance, low-resolution video.
    pub fn live(silence_ms: Option<u64>) -> Self {
        Self {
            input_audio_transcription: true,
            silence_duration_ms: silence_ms,
            media_resolution: Some("MEDIA_RESOLUTION_LOW".into()),
            ..Self::default()
        }
    }

    /// Seconds between frames at the (clamped) frame rate.
    pub fn min_frame_interval(&self) -> f64 {
        1.0 / self.max_fps.clamp(0.05, MAX_VIDEO_FPS)
    }
}

/// The first client message, `BidiGenerateContentSetup`.
pub fn build_setup_message(
    model: &str,
    cfg: &SessionConfig,
    system: &str,
    tools: &[ToolSpec],
    max_tokens: Option<u64>,
    handle: Option<&str>,
) -> Value {
    let model_resource = if model.starts_with("models/") {
        model.to_string()
    } else {
        format!("models/{model}")
    };
    let mut gen_cfg = Map::new();
    gen_cfg.insert("responseModalities".into(), json!(cfg.response_modalities));
    if let Some(n) = max_tokens.filter(|n| *n > 0) {
        gen_cfg.insert("maxOutputTokens".into(), json!(n));
    }
    if let Some(r) = cfg.media_resolution.as_deref().filter(|r| !r.is_empty()) {
        gen_cfg.insert("mediaResolution".into(), json!(r));
    }
    if let Some(t) = cfg.thinking_level.as_deref().filter(|t| !t.is_empty()) {
        gen_cfg.insert("thinkingConfig".into(), json!({"thinkingLevel": t}));
    }
    let mut setup = Map::new();
    setup.insert("model".into(), json!(model_resource));
    setup.insert("generationConfig".into(), Value::Object(gen_cfg));
    if !system.is_empty() {
        setup.insert("systemInstruction".into(), json!({"parts": [{"text": system}]}));
    }
    if !tools.is_empty() {
        // Deeper thinking (LOW/MEDIUM/HIGH) needs NON_BLOCKING declarations.
        let non_blocking = cfg
            .thinking_level
            .as_deref()
            .is_some_and(|t| matches!(t.trim().to_ascii_uppercase().as_str(), "LOW" | "MEDIUM" | "HIGH"));
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut d = Map::new();
                d.insert("name".into(), json!(t.name));
                d.insert("description".into(), json!(t.description));
                if truthy(Some(&t.parameters)) {
                    d.insert("parameters".into(), t.parameters.clone());
                }
                if non_blocking {
                    d.insert("behavior".into(), json!("NON_BLOCKING"));
                }
                Value::Object(d)
            })
            .collect();
        setup.insert("tools".into(), json!([{"functionDeclarations": decls}]));
    }
    if cfg.output_audio_transcription {
        setup.insert("outputAudioTranscription".into(), json!({}));
    }
    if cfg.input_audio_transcription {
        setup.insert("inputAudioTranscription".into(), json!({}));
    }
    let mut rt = Map::new();
    rt.insert("activityHandling".into(), json!(cfg.activity_handling));
    let mut aad = Map::new();
    if cfg.disable_automatic_vad {
        aad.insert("disabled".into(), json!(true));
    }
    if let Some(ms) = cfg.silence_duration_ms {
        aad.insert("silenceDurationMs".into(), json!(ms));
    }
    if let Some(ms) = cfg.prefix_padding_ms {
        aad.insert("prefixPaddingMs".into(), json!(ms));
    }
    if !aad.is_empty() {
        rt.insert("automaticActivityDetection".into(), Value::Object(aad));
    }
    if let Some(c) = cfg.turn_coverage.as_deref().filter(|c| !c.is_empty()) {
        rt.insert("turnCoverage".into(), json!(c));
    }
    setup.insert("realtimeInputConfig".into(), Value::Object(rt));
    if cfg.enable_context_compression {
        let mut sliding = Map::new();
        if let Some(n) = cfg.compression_target_tokens {
            sliding.insert("targetTokens".into(), json!(n.to_string()));
        }
        let mut comp = Map::new();
        comp.insert("slidingWindow".into(), Value::Object(sliding));
        if let Some(n) = cfg.compression_trigger_tokens {
            comp.insert("triggerTokens".into(), json!(n.to_string()));
        }
        setup.insert("contextWindowCompression".into(), Value::Object(comp));
    }
    if cfg.enable_session_resumption {
        let mut res = Map::new();
        if let Some(h) = handle.filter(|h| !h.is_empty()) {
            res.insert("handle".into(), json!(h));
        }
        setup.insert("sessionResumption".into(), Value::Object(res));
    }
    if cfg.proactive_video {
        setup.insert(
            "proactivity".into(),
            json!({"proactiveAudio": true, "proactiveVideo": true}),
        );
    }
    json!({"setup": setup})
}

/// `usageMetadata` -> Usage. Each turn bills the whole context window.
pub fn usage_from(meta: &Value) -> Usage {
    let mut u = Usage::default();
    let details = |key: &str| meta.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let prompt = details("promptTokensDetails");
    for d in &prompt {
        let n = count(d.get("tokenCount"));
        match d.get("modality").and_then(Value::as_str) {
            Some("AUDIO") => u.in_audio += n,
            Some("IMAGE" | "VIDEO") => u.in_image += n,
            _ => u.in_text += n,
        }
    }
    if prompt.is_empty() {
        u.in_text += count(meta.get("promptTokenCount"));
    }
    let response = details("responseTokensDetails");
    for d in &response {
        let n = count(d.get("tokenCount"));
        if d.get("modality").and_then(Value::as_str) == Some("AUDIO") {
            u.out_audio += n;
        } else {
            u.out_text += n;
        }
    }
    if response.is_empty() {
        u.out_text += count(meta.get("responseTokenCount"));
    }
    u.out_text += count(meta.get("thoughtsTokenCount"));
    u
}

fn text_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The live events in one server message.
pub fn events_from(msg: &Value) -> Vec<LiveEvent> {
    let mut out = Vec::new();
    if let Some(err) = msg.get("error") {
        out.push(LiveEvent::Error(first_truthy(
            &[err.get("status"), err.get("code")],
            "error",
        )));
        return out;
    }
    if let Some(call) = msg.get("toolCall").and_then(Value::as_object) {
        for fc in call
            .get("functionCalls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.push(LiveEvent::ToolCall {
                call_id: fc.get("id").map(py_str).unwrap_or_default(),
                name: fc.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                args: fc.get("args").and_then(Value::as_object).cloned().unwrap_or_default(),
            });
        }
    }
    let cancel = msg
        .get("toolCallCancellation")
        .filter(|v| truthy(Some(v)))
        .or_else(|| msg.get("tool_call_cancellation"));
    if let Some(cancel) = cancel.and_then(Value::as_object) {
        let ids: Vec<String> = cancel
            .get("ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(py_str)
            .collect();
        if !ids.is_empty() {
            out.push(LiveEvent::ToolCancel(ids));
        }
    }
    if let Some(va) = msg.get("voiceActivity").and_then(Value::as_object) {
        out.push(LiveEvent::Activity(
            va.get("type").and_then(Value::as_str) == Some("ACTIVITY_START"),
        ));
    }
    if let Some(sc) = msg.get("serverContent").and_then(Value::as_object) {
        if let Some(tx) = sc.get("inputTranscription").and_then(Value::as_object)
            && let Some(text) = text_of(tx.get("text"))
        {
            out.push(LiveEvent::TranscriptIn {
                text: text.to_string(),
                final_: truthy(tx.get("finished")),
            });
        }
        if truthy(sc.get("interrupted")) {
            out.push(LiveEvent::Interrupted);
        }
        if let Some(turn) = sc.get("modelTurn").and_then(Value::as_object) {
            for part in turn.get("parts").and_then(Value::as_array).into_iter().flatten() {
                let Some(part) = part.as_object() else { continue };
                if truthy(part.get("thought")) {
                    continue;
                }
                if let Some(inline) = part.get("inlineData").and_then(Value::as_object)
                    && let Some(data) = text_of(inline.get("data"))
                    && let Ok(pcm) = base64::engine::general_purpose::STANDARD.decode(data)
                {
                    out.push(LiveEvent::AudioOut(pcm));
                }
                if let Some(text) = text_of(part.get("text")) {
                    out.push(LiveEvent::TranscriptOut(text.to_string()));
                }
            }
        }
        if let Some(tx) = sc.get("outputTranscription").and_then(Value::as_object)
            && let Some(text) = text_of(tx.get("text"))
        {
            out.push(LiveEvent::TranscriptOut(text.to_string()));
        }
        if truthy(sc.get("turnComplete")) && sc.get("interactionStatus").and_then(Value::as_str) != Some("IN_PROGRESS")
        {
            out.push(LiveEvent::TurnComplete);
        }
    }
    if let Some(meta) = msg.get("usageMetadata").filter(|m| m.is_object()) {
        out.push(LiveEvent::Usage(usage_from(meta)));
    }
    out
}

/// Resumption and rotation state (LiveSessionState).
#[derive(Debug, Default)]
struct Control {
    handle: Option<String>,
    handle_at: Option<Instant>,
    resumable: bool,
    go_away: bool,
    reconnects: u64,
}

impl Control {
    fn valid_handle(&self) -> Option<String> {
        let at = self.handle_at?;
        (at.elapsed() < RESUMPTION_HANDLE_TTL)
            .then(|| self.handle.clone())
            .flatten()
            .filter(|h| !h.is_empty())
    }

    fn update(&mut self, msg: &Value) {
        let pick = |a: &str, b: &str| {
            msg.get(a)
                .filter(|v| truthy(Some(v)))
                .or_else(|| msg.get(b))
                .and_then(Value::as_object)
                .cloned()
        };
        if let Some(update) = pick("sessionResumptionUpdate", "session_resumption_update") {
            self.resumable = truthy(update.get("resumable"));
            let handle = text_of(update.get("newHandle")).or_else(|| text_of(update.get("new_handle")));
            if let Some(h) = handle {
                self.handle = Some(h.to_string());
                self.handle_at = Some(Instant::now());
            }
        }
        if pick("goAway", "go_away").is_some() {
            self.go_away = true;
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Inner {
    model: String,
    key: String,
    base_url: String,
    cfg: SessionConfig,
    link: Link,
    tx: mpsc::UnboundedSender<LiveEvent>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<LiveEvent>>>,
    ctl: Mutex<Control>,
    setup: Mutex<(String, Vec<ToolSpec>)>,
    last_frame: Mutex<Option<Instant>>,
    frames_sent: AtomicU64,
    frames_dropped: AtomicU64,
    reader: Mutex<Option<AbortHandle>>,
}

enum Next {
    Msg(Value),
    Closed(String),
}

impl Inner {
    fn closed_error(&self, frame: Option<&CloseFrame>) -> String {
        let code = frame.map_or(1006, |f| u16::from(f.code));
        let reason = frame.map(|f| f.reason.trim().to_string()).unwrap_or_default();
        let reason = rustfall_llm::redact::redact(&reason, std::slice::from_ref(&self.key));
        if reason.is_empty() {
            format!("Gemini Live WebSocket closed (code={code})")
        } else {
            format!("Gemini Live WebSocket closed (code={code}, reason={reason})")
        }
    }

    async fn next(&self, stream: &mut WsStream) -> Next {
        loop {
            let raw = match stream.next().await {
                Some(Ok(Message::Text(t))) => t.to_string(),
                Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                Some(Ok(Message::Close(f))) => return Next::Closed(self.closed_error(f.as_ref())),
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Next::Closed(self.closed_error(None)),
            };
            return match serde_json::from_str::<Value>(&raw) {
                Ok(v) if v.is_object() => {
                    lock(&self.ctl).update(&v);
                    Next::Msg(v)
                }
                _ => Next::Closed("Gemini Live sent a non-object WebSocket payload".into()),
            };
        }
    }

    /// Open a socket, send `setup` (with the resumption handle when there
    /// is one) and wait for `setupComplete`.
    async fn open(&self) -> Result<WsStream, String> {
        let url = build_ws_url(&self.base_url);
        let socket = ws::open(&url, &[("x-goog-api-key", &self.key)]).await?;
        let (mut sink, mut stream) = socket.split();
        let handle = lock(&self.ctl).valid_handle();
        let setup = {
            let (system, tools) = &*lock(&self.setup);
            build_setup_message(&self.model, &self.cfg, system, tools, None, handle.as_deref())
        };
        sink.send(Message::text(setup.to_string()))
            .await
            .map_err(|e| format!("Gemini Live WebSocket send failed: {}", ws::ws_error(&e)))?;
        let wait = async {
            loop {
                match self.next(&mut stream).await {
                    Next::Closed(e) => return Err(e),
                    Next::Msg(msg) => {
                        if let Some(err) = msg.get("error") {
                            let status = first_truthy(&[err.get("status"), err.get("code")], "unknown");
                            let status = rustfall_llm::redact::redact(&status, std::slice::from_ref(&self.key));
                            return Err(format!("Gemini Live setup error: {status}"));
                        }
                        if msg.get("setupComplete").is_some() || msg.get("setup_complete").is_some() {
                            return Ok(());
                        }
                    }
                }
            }
        };
        match tokio::time::timeout(self.cfg.recv_timeout, wait).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("TimeoutError: Gemini Live did not finish setup".into()),
        }
        self.link.set(sink).await;
        self.link.touch();
        Ok(stream)
    }

    /// A new socket that resumes the session (no reconnect budget).
    async fn rotate(&self) -> Result<WsStream, String> {
        self.link.detach().await;
        {
            let mut ctl = lock(&self.ctl);
            ctl.reconnects += 1;
            ctl.go_away = false;
        }
        self.open().await
    }

    fn put(&self, ev: LiveEvent) {
        let _ = self.tx.send(ev);
    }

    /// Server messages -> events, rotating the socket after `goAway` and
    /// when it drops while a resumption handle is valid.
    async fn read(self: Arc<Self>, mut stream: WsStream) {
        loop {
            let rotate_now = {
                let ctl = lock(&self.ctl);
                ctl.go_away && ctl.valid_handle().is_some()
            };
            if rotate_now {
                match self.rotate().await {
                    Ok(s) => stream = s,
                    Err(e) => return self.finish(e),
                }
            }
            match self.next(&mut stream).await {
                Next::Msg(msg) => {
                    for ev in events_from(&msg) {
                        self.put(ev);
                    }
                }
                Next::Closed(e) => {
                    let resumable = !self.link.is_closed()
                        && self.cfg.enable_session_resumption
                        && lock(&self.ctl).valid_handle().is_some();
                    if resumable && let Ok(s) = self.rotate().await {
                        stream = s;
                        continue;
                    }
                    return self.finish(e);
                }
            }
        }
    }

    fn finish(&self, error: String) {
        self.put(LiveEvent::Error(error));
        self.put(LiveEvent::Closed);
    }

    async fn send(&self, payload: Value) -> Result<(), String> {
        self.link.send(&payload).await
    }
}

/// The Gemini Live backend.
pub struct GeminiLiveBackend {
    inner: Arc<Inner>,
}

impl GeminiLiveBackend {
    /// Err without a key.
    pub fn new(model: &str, api_key: Option<String>, base_url: &str, cfg: SessionConfig) -> Result<Self, String> {
        let Some(key) = api_key.filter(|k| !k.is_empty()) else {
            return Err("no Gemini API key (set GEMINI_API_KEY)".into());
        };
        let model = if model.is_empty() { DEFAULT_MODEL } else { model };
        let base = if base_url.is_empty() {
            DEFAULT_BASE_URL
        } else {
            base_url
        };
        let (tx, rx) = mpsc::unbounded_channel();
        Ok(Self {
            inner: Arc::new(Inner {
                model: model.trim_start_matches("models/").to_string(),
                key,
                base_url: base.trim_end_matches('/').to_string(),
                cfg,
                link: Link::new("Gemini Live", true),
                tx,
                rx: Mutex::new(Some(rx)),
                ctl: Mutex::new(Control::default()),
                setup: Mutex::new((String::new(), Vec::new())),
                last_frame: Mutex::new(None),
                frames_sent: AtomicU64::new(0),
                frames_dropped: AtomicU64::new(0),
                reader: Mutex::new(None),
            }),
        })
    }

    /// Sockets opened after the first (goAway, drops).
    pub fn reconnects(&self) -> u64 {
        lock(&self.inner.ctl).reconnects
    }

    pub fn frames_sent(&self) -> u64 {
        self.inner.frames_sent.load(Ordering::SeqCst)
    }

    /// Frames skipped by the 1 fps cap.
    pub fn frames_dropped(&self) -> u64 {
        self.inner.frames_dropped.load(Ordering::SeqCst)
    }

    fn stop_reader(&self) {
        if let Some(h) = lock(&self.inner.reader).take() {
            h.abort();
        }
    }
}

impl Drop for GeminiLiveBackend {
    fn drop(&mut self) {
        // The reader holds the session: end it with the backend.
        self.stop_reader();
    }
}

impl LiveBackend for GeminiLiveBackend {
    fn name(&self) -> String {
        format!("gemini-live:{}", self.inner.model)
    }

    fn model(&self) -> String {
        self.inner.model.clone()
    }

    fn max_fps(&self) -> f64 {
        MAX_VIDEO_FPS
    }

    fn audio_rate(&self) -> u32 {
        AUDIO_RATE
    }

    fn idle_s(&self) -> f64 {
        self.inner.link.last_send().map_or(0.0, |t| t.elapsed().as_secs_f64())
    }

    fn connect<'a>(&'a self, system: &'a str, tools: &'a [ToolSpec]) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.stop_reader();
            *lock(&self.inner.setup) = (system.to_string(), tools.to_vec());
            let stream = self.inner.open().await?;
            let task = tokio::spawn(self.inner.clone().read(stream));
            *lock(&self.inner.reader) = Some(task.abort_handle());
            Ok(())
        })
    }

    fn send_audio<'a>(&'a self, pcm: &'a [u8], rate: u32) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let chunk = resample_pcm16(pcm, rate, AUDIO_RATE);
            if chunk.is_empty() {
                return Ok(());
            }
            let data = base64::engine::general_purpose::STANDARD.encode(&chunk);
            self.inner
                .send(json!({"realtimeInput": {"audio": {"mimeType": format!("audio/pcm;rate={AUDIO_RATE}"), "data": data}}}))
                .await
        })
    }

    fn send_frame<'a>(&'a self, frame: &'a ScreenFrame, _note: &'a str) -> BoxFut<'a, Result<bool, String>> {
        Box::pin(async move {
            {
                let mut last = lock(&self.inner.last_frame);
                if last.is_some_and(|t| t.elapsed().as_secs_f64() < self.inner.cfg.min_frame_interval()) {
                    self.inner.frames_dropped.fetch_add(1, Ordering::SeqCst);
                    return Ok(false);
                }
                *last = Some(Instant::now());
            }
            self.inner
                .send(json!({"realtimeInput": {"video": {"mimeType": frame.image.mime(), "data": frame.image.b64()}}}))
                .await?;
            self.inner.frames_sent.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })
    }

    fn send_text<'a>(&'a self, text: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            if text.is_empty() {
                return Ok(());
            }
            self.inner.send(json!({"realtimeInput": {"text": text}})).await
        })
    }

    fn send_tool_result<'a>(
        &'a self,
        call_id: &'a str,
        name: &'a str,
        result: &'a Value,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.inner
                .send(
                    json!({"toolResponse": {"functionResponses": [{"id": call_id, "name": name, "response": result}]}}),
                )
                .await
        })
    }

    fn events(&self) -> Option<mpsc::UnboundedReceiver<LiveEvent>> {
        lock(&self.inner.rx).take()
    }

    fn close(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            self.stop_reader();
            self.inner.link.close().await;
        })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
