//! `gemini-live:` as the planner (providers/gemini_live.py,
//! `GeminiLiveProvider.stream`): one turn per WebSocket on the Gemini Live
//! API, text out of the model turn and of the audio transcription.
//!
//! The session resumption handle the server hands out is kept by the
//! provider (two hours), so the next turn, and a socket that drops in the
//! middle of a turn, resume the same server-side session.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::redact::redact;
use crate::ws::{self, WsSink, WsStream, first_truthy, truthy};
use crate::{CoordinateSpace, EventStream, Message, Provider, ProviderError, Request, Role, StreamEvent, WireFormat};

pub const DEFAULT_MODEL: &str = "gemini-4-live";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// A resumption handle lives two hours (Gemini Live API docs).
pub const HANDLE_TTL: Duration = Duration::from_secs(2 * 60 * 60);
const RECV_TIMEOUT: Duration = Duration::from_secs(60);
/// Gemini Live takes at most one frame a second; extra frames are dropped.
const MIN_FRAME_INTERVAL: Duration = Duration::from_secs(1);
const MAX_RECONNECTS: u32 = 3;
/// Sent when a turn has no messages (realtimeInput.text).
pub const DEFAULT_PROMPT: &str = "Describe what is on screen and suggest the next step.";

/// Build the BidiGenerateContent WebSocket URL from a Gemini REST base URL.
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

/// The `setup` message of the planner's session (the default
/// `LiveSessionConfig`: audio out with its transcription, barge-in,
/// context compression and session resumption).
pub fn setup_message(model: &str, system: &str, max_tokens: u32, handle: Option<&str>) -> Value {
    let resource = if model.starts_with("models/") {
        model.to_string()
    } else {
        format!("models/{model}")
    };
    let mut gen_cfg = json!({"responseModalities": ["AUDIO"]});
    if max_tokens > 0 {
        gen_cfg["maxOutputTokens"] = json!(max_tokens);
    }
    let mut setup = Map::new();
    setup.insert("model".into(), json!(resource));
    setup.insert("generationConfig".into(), gen_cfg);
    if !system.is_empty() {
        setup.insert("systemInstruction".into(), json!({"parts": [{"text": system}]}));
    }
    setup.insert("outputAudioTranscription".into(), json!({}));
    setup.insert(
        "realtimeInputConfig".into(),
        json!({"activityHandling": "START_OF_ACTIVITY_INTERRUPTS"}),
    );
    setup.insert("contextWindowCompression".into(), json!({"slidingWindow": {}}));
    let mut resumption = Map::new();
    if let Some(h) = handle.filter(|h| !h.is_empty()) {
        resumption.insert("handle".into(), json!(h));
    }
    setup.insert("sessionResumption".into(), Value::Object(resumption));
    json!({"setup": setup})
}

/// `clientContent` for the conversation (system messages go in the setup).
pub fn client_content(messages: &[Message]) -> Value {
    let turns: Vec<Value> = messages
        .iter()
        .filter(|m| m.role != Role::System)
        .map(|m| {
            let role = if m.role == Role::Assistant { "model" } else { "user" };
            json!({"role": role, "parts": [{"text": m.content}]})
        })
        .collect();
    json!({"clientContent": {"turns": turns, "turnComplete": true}})
}

/// Resumption state kept between turns (`LiveSessionState`).
#[derive(Debug, Default)]
pub struct LiveState {
    pub handle: Option<String>,
    pub handle_at: Option<Instant>,
    pub resumable: bool,
    pub go_away: bool,
    pub reconnects: u32,
}

impl LiveState {
    pub fn valid_handle(&self, now: Instant) -> Option<String> {
        let at = self.handle_at?;
        let h = self.handle.as_ref().filter(|h| !h.is_empty())?;
        (now.duration_since(at) < HANDLE_TTL).then(|| h.clone())
    }

    /// sessionResumptionUpdate and goAway, wherever they come.
    pub fn control(&mut self, msg: &Map<String, Value>, now: Instant) {
        if let Some(Value::Object(update)) = either(msg, "sessionResumptionUpdate", "session_resumption_update") {
            self.resumable = truthy(update.get("resumable"));
            if let Some(Value::String(h)) = either(update, "newHandle", "new_handle")
                && !h.is_empty()
            {
                self.handle = Some(h.clone());
                self.handle_at = Some(now);
            }
        }
        if let Some(Value::Object(_)) = either(msg, "goAway", "go_away") {
            self.go_away = true;
        }
    }
}

/// `m.get(a) or m.get(b)`.
fn either<'a>(m: &'a Map<String, Value>, a: &str, b: &str) -> Option<&'a Value> {
    let first = m.get(a);
    if truthy(first) { first } else { m.get(b) }
}

/// What one server message means for the turn.
#[derive(Debug, PartialEq)]
pub enum Step {
    Out(Vec<StreamEvent>),
    /// No server content (resumption, goAway, usage alone).
    Control(Vec<StreamEvent>),
    Done(Vec<StreamEvent>),
}

/// One server message of a turn (`receive_turn`), after its control fields.
pub fn turn_message(msg: &Map<String, Value>) -> Result<Step, ProviderError> {
    if let Some(err) = msg.get("error") {
        let status = first_truthy(&[err.get("status"), err.get("code")], "unknown");
        return Err(ProviderError::Failed(format!("Gemini Live error: {status}")));
    }
    let mut out = Vec::new();
    if let Some(Value::Object(usage)) = either(msg, "usageMetadata", "usage_metadata") {
        let input = usage.get("promptTokenCount").filter(|v| !v.is_null());
        let output = usage.get("responseTokenCount").filter(|v| !v.is_null());
        if input.is_some() || output.is_some() {
            out.push(StreamEvent::Usage {
                input: input.map(|v| ws::count(Some(v))),
                output: output.map(|v| ws::count(Some(v))),
            });
        }
    }
    let Some(Value::Object(content)) = either(msg, "serverContent", "server_content") else {
        return Ok(Step::Control(out));
    };
    if truthy(content.get("interrupted")) {
        // Barge-in cancelled the generation: the turn ends here.
        return Ok(Step::Done(out));
    }
    if let Some(Value::Object(turn)) = either(content, "modelTurn", "model_turn")
        && let Some(Value::Array(parts)) = turn.get("parts")
    {
        for part in parts {
            let Value::Object(part) = part else { continue };
            if truthy(part.get("thought")) {
                continue;
            }
            if let Some(Value::String(t)) = part.get("text")
                && !t.is_empty()
            {
                out.push(StreamEvent::Text(t.clone()));
            }
        }
    }
    if let Some(Value::Object(tx)) = either(content, "outputTranscription", "output_transcription")
        && let Some(Value::String(t)) = tx.get("text")
        && !t.is_empty()
    {
        out.push(StreamEvent::Text(t.clone()));
    }
    let complete = truthy(either(content, "turnComplete", "turn_complete"));
    let status = either(content, "interactionStatus", "interaction_status");
    if complete && status.and_then(Value::as_str) != Some("IN_PROGRESS") {
        return Ok(Step::Done(out));
    }
    Ok(Step::Out(out))
}

pub struct GeminiLiveProvider {
    name: String,
    pub model: String,
    key: Option<String>,
    base_url: String,
    pub state: Arc<Mutex<LiveState>>,
    /// How long to wait for each server message (tests shorten it).
    pub recv_timeout: Duration,
}

impl GeminiLiveProvider {
    pub fn new(model: &str, key: Option<String>, base_url: &str) -> Self {
        let model = if model.is_empty() { DEFAULT_MODEL } else { model };
        let model = model.strip_prefix("models/").unwrap_or(model).to_string();
        let base = if base_url.is_empty() {
            DEFAULT_BASE_URL
        } else {
            base_url
        };
        Self {
            name: format!("gemini-live:{model}"),
            model,
            key,
            base_url: base.trim_end_matches('/').to_string(),
            state: Arc::new(Mutex::new(LiveState::default())),
            recv_timeout: RECV_TIMEOUT,
        }
    }
}

fn failed(text: impl Into<String>) -> ProviderError {
    ProviderError::Failed(text.into())
}

/// One socket of the session: open, `setup`, wait for `setupComplete`.
struct Conn {
    url: String,
    key: String,
    model: String,
    system: String,
    max_tokens: u32,
    state: Arc<Mutex<LiveState>>,
    timeout: Duration,
}

impl Conn {
    fn now_handle(&self) -> Option<String> {
        self.state.lock().unwrap().valid_handle(Instant::now())
    }

    fn closed(&self, frame: Option<(u16, String)>) -> ProviderError {
        let (code, reason) = frame.unwrap_or((1006, String::new()));
        let reason = redact(reason.trim(), std::slice::from_ref(&self.key));
        if reason.is_empty() {
            failed(format!("Gemini Live WebSocket closed (code={code})"))
        } else {
            failed(format!("Gemini Live WebSocket closed (code={code}, reason={reason})"))
        }
    }

    async fn connect(&self) -> Result<(WsSink, WsStream), ProviderError> {
        let ws = ws::open(&self.url, &[("x-goog-api-key", self.key.as_str())])
            .await
            .map_err(|e| {
                failed(format!(
                    "Gemini Live connect failed: {}",
                    redact(&e, std::slice::from_ref(&self.key))
                ))
            })?;
        let (mut sink, mut source) = ws.split();
        let setup = setup_message(&self.model, &self.system, self.max_tokens, self.now_handle().as_deref());
        send(&mut sink, &setup).await?;
        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let next = tokio::time::timeout_at(deadline, source.next())
                .await
                .map_err(|_| failed("Gemini Live setup timed out"))?;
            let msg = match self.decode(next)? {
                Ok(msg) => msg,
                Err(frame) => return Err(self.closed(frame)),
            };
            self.state.lock().unwrap().control(&msg, Instant::now());
            if let Some(err) = msg.get("error") {
                let status = first_truthy(&[err.get("status"), err.get("code")], "unknown");
                let status = redact(&status, std::slice::from_ref(&self.key));
                return Err(failed(format!("Gemini Live setup error: {status}")));
            }
            if msg.contains_key("setupComplete") || msg.contains_key("setup_complete") {
                return Ok((sink, source));
            }
        }
    }

    /// A JSON object, or the close frame (code, reason) when the socket ended.
    #[allow(clippy::type_complexity)]
    fn decode(
        &self,
        next: Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>,
    ) -> Result<Result<Map<String, Value>, Option<(u16, String)>>, ProviderError> {
        let text = match next {
            Some(Ok(WsMessage::Text(t))) => t.to_string(),
            Some(Ok(WsMessage::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
            Some(Ok(WsMessage::Close(frame))) => {
                return Ok(Err(frame.map(|f| (u16::from(f.code), f.reason.to_string()))));
            }
            Some(Ok(_)) => return Ok(Ok(Map::new())),
            Some(Err(_)) | None => return Ok(Err(None)),
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => Ok(Ok(m)),
            Ok(_) => Err(failed("Gemini Live sent a non-object WebSocket payload")),
            Err(_) => Err(failed("Gemini Live sent a message that is not JSON")),
        }
    }

    /// `reconnect()`: a new socket with the saved handle, within the budget.
    fn may_reconnect(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.reconnects >= MAX_RECONNECTS || st.valid_handle(Instant::now()).is_none() {
            return false;
        }
        st.reconnects += 1;
        st.go_away = false;
        true
    }
}

async fn send(sink: &mut WsSink, payload: &Value) -> Result<(), ProviderError> {
    sink.send(WsMessage::text(payload.to_string()))
        .await
        .map_err(|e| failed(format!("Gemini Live send failed: {}", ws::ws_error(&e))))
}

impl Provider for GeminiLiveProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn format(&self) -> Option<WireFormat> {
        None
    }
    fn base_url(&self) -> &str {
        &self.base_url
    }
    fn supports_images(&self) -> bool {
        true
    }
    /// Gemini models point on a 0-1000 grid.
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Norm1000
    }

    fn stream(&self, req: Request) -> EventStream {
        let Some(key) = self.key.clone().filter(|k| !k.is_empty()) else {
            let err = failed("no Gemini API key (set GEMINI_API_KEY)");
            return Box::pin(futures_util::stream::once(async move { Err(err) }));
        };
        let system: Vec<&str> = req
            .messages
            .iter()
            .filter(|m| m.role == Role::System && !m.content.is_empty())
            .map(|m| m.content.as_str())
            .collect();
        let system = system.join("\n\n");
        let conn = Conn {
            url: build_ws_url(&self.base_url),
            key,
            model: self.model.clone(),
            system,
            max_tokens: req.max_tokens,
            state: self.state.clone(),
            timeout: self.recv_timeout,
        };
        Box::pin(async_stream::try_stream! {
            let (mut sink, mut source) = conn.connect().await?;
            yield StreamEvent::Headers;
            // At most one frame a second: frames sent together are dropped.
            let mut last_frame: Option<Instant> = None;
            for frame in &req.images {
                let now = Instant::now();
                if last_frame.is_some_and(|t| now.duration_since(t) < MIN_FRAME_INTERVAL) {
                    continue;
                }
                last_frame = Some(now);
                let video = json!({"realtimeInput": {"video": {"mimeType": frame.mime(), "data": frame.b64()}}});
                send(&mut sink, &video).await?;
            }
            if req.messages.iter().any(|m| m.role != Role::System) {
                send(&mut sink, &client_content(&req.messages)).await?;
            } else {
                send(&mut sink, &json!({"realtimeInput": {"text": DEFAULT_PROMPT}})).await?;
            }
            loop {
                let next = tokio::time::timeout(conn.timeout, source.next())
                    .await
                    .map_err(|_| failed("Gemini Live receive timed out"))?;
                let msg = match conn.decode(next)? {
                    Ok(msg) => msg,
                    Err(frame) => {
                        if conn.may_reconnect() {
                            let _ = sink.close().await;
                            (sink, source) = conn.connect().await?;
                            continue;
                        }
                        Err(conn.closed(frame))?
                    }
                };
                conn.state.lock().unwrap().control(&msg, Instant::now());
                match turn_message(&msg)? {
                    Step::Out(events) => {
                        for e in events {
                            yield e;
                        }
                    }
                    Step::Control(events) => {
                        for e in events {
                            yield e;
                        }
                        // Between turns after goAway: move to a new socket now.
                        let rotate = {
                            let st = conn.state.lock().unwrap();
                            st.go_away && st.resumable && st.valid_handle(Instant::now()).is_some()
                        };
                        if rotate && conn.may_reconnect() {
                            let _ = sink.close().await;
                            (sink, source) = conn.connect().await?;
                        }
                    }
                    Step::Done(events) => {
                        for e in events {
                            yield e;
                        }
                        break;
                    }
                }
            }
            let _ = sink.close().await;
        })
    }
}
