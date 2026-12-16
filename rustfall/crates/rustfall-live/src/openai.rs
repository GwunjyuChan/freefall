//! OpenAI Realtime backend (live/openai.py), gpt-realtime-2.1, and Qwen Omni
//! (live/qwen.py), which speaks the same events.
//!
//! One persistent WebSocket with server VAD (barge-in cancels the reply),
//! audio in at 24 kHz, screen frames as still `input_image` conversation
//! items, and function calling. Realtime has no video input, so every frame
//! is a separate image item that stays in the context: changed regions go
//! as crops when they are small, and old image items are deleted so the
//! 128K context does not fill up.
//!
//! Qwen Omni (Alibaba Model Studio, qwen3.8-omni-flash-realtime) is
//! EXPERIMENTAL and untested against the live API, as in the Python brain:
//! images go in with `input_image_buffer.append` (raw base64 JPEG), auth is
//! `Authorization: Bearer $DASHSCOPE_API_KEY` against
//! wss://dashscope-intl.aliyuncs.com/api-ws/v1/realtime (Singapore; set
//! `base_urls.dashscope` for mainland China). Whether the realtime Omni
//! models call tools is not confirmed; if they never do, use Gemini Live or
//! OpenAI Realtime.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use futures_util::StreamExt;
use rustfall_brain::decide::structured::py_dumps;
use rustfall_brain::screen::ScreenFrame;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::base::{BoxFut, LiveBackend, LiveEvent, ToolSpec, Usage, resample_pcm16};
use crate::ws::{self, Link, WsStream, count, first_truthy};

pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const QWEN_BASE_URL: &str = "https://dashscope-intl.aliyuncs.com/api-ws/v1";
pub const OPENAI_MODEL: &str = "gpt-realtime-2.1";
pub const QWEN_MODEL: &str = "qwen3.8-omni-flash-realtime";

/// Which service speaks the Realtime events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    OpenAi,
    Qwen,
}

impl Flavor {
    pub fn vendor(self) -> &'static str {
        match self {
            Flavor::OpenAi => "openai",
            Flavor::Qwen => "qwen",
        }
    }

    fn key_env(self) -> &'static str {
        match self {
            Flavor::OpenAi => "OPENAI_API_KEY",
            Flavor::Qwen => "DASHSCOPE_API_KEY",
        }
    }

    pub fn audio_rate(self) -> u32 {
        match self {
            Flavor::OpenAi => 24_000,
            Flavor::Qwen => 16_000,
        }
    }

    /// OpenAI bills every image item on each reply: one every 2 s.
    pub fn max_fps(self) -> f64 {
        match self {
            Flavor::OpenAi => 0.5,
            Flavor::Qwen => 1.0,
        }
    }
}

/// `usage` of `response.done` -> Usage.
pub fn usage_from(u: &Value) -> Usage {
    let empty = Map::new();
    let i = u
        .get("input_token_details")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let o = u
        .get("output_token_details")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut out = Usage {
        in_text: count(i.get("text_tokens")),
        in_audio: count(i.get("audio_tokens")),
        in_image: count(i.get("image_tokens")),
        out_text: count(o.get("text_tokens")),
        out_audio: count(o.get("audio_tokens")),
    };
    if i.is_empty() && count(u.get("input_tokens")) > 0 {
        out.in_text = count(u.get("input_tokens"));
    }
    if o.is_empty() && count(u.get("output_tokens")) > 0 {
        out.out_text = count(u.get("output_tokens"));
    }
    out
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// The live events in one server event.
pub fn events_from(ev: &Value) -> Vec<LiveEvent> {
    let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
    let one = match kind {
        "response.output_text.delta" | "response.output_audio_transcript.delta" => {
            LiveEvent::TranscriptOut(str_of(ev, "delta"))
        }
        "response.output_audio.delta" => {
            let data = str_of(ev, "delta");
            match base64::engine::general_purpose::STANDARD.decode(data) {
                Ok(pcm) => LiveEvent::AudioOut(pcm),
                Err(_) => return Vec::new(),
            }
        }
        "conversation.item.input_audio_transcription.delta" => LiveEvent::TranscriptIn {
            text: str_of(ev, "delta"),
            final_: false,
        },
        "conversation.item.input_audio_transcription.completed" => LiveEvent::TranscriptIn {
            text: str_of(ev, "transcript"),
            final_: true,
        },
        "input_audio_buffer.speech_started" => LiveEvent::Activity(true),
        "input_audio_buffer.speech_stopped" => LiveEvent::Activity(false),
        "response.function_call_arguments.done" => {
            let raw = ev.get("arguments");
            let text = raw.and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("{}");
            let args = match serde_json::from_str::<Value>(text) {
                Ok(Value::Object(m)) => m,
                _ => {
                    let mut m = Map::new();
                    m.insert("_raw".into(), raw.cloned().unwrap_or(Value::Null));
                    m
                }
            };
            LiveEvent::ToolCall {
                call_id: str_of(ev, "call_id"),
                name: str_of(ev, "name"),
                args,
            }
        }
        "response.done" => {
            let mut out = Vec::new();
            let resp = ev.get("response").cloned().unwrap_or(Value::Null);
            if resp.get("status").and_then(Value::as_str) == Some("cancelled") {
                out.push(LiveEvent::Interrupted);
            }
            if let Some(u) = resp.get("usage").filter(|u| ws::truthy(Some(u))) {
                out.push(LiveEvent::Usage(usage_from(u)));
            }
            out.push(LiveEvent::TurnComplete);
            return out;
        }
        "error" => {
            let err = ev.get("error").cloned().unwrap_or(Value::Null);
            LiveEvent::Error(first_truthy(&[err.get("code"), err.get("message")], "error"))
        }
        _ => return Vec::new(),
    };
    vec![one]
}

fn tool_json(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters}))
        .collect()
}

/// The `session.update` that configures the conversation.
pub fn session_update(
    flavor: Flavor,
    system: &str,
    tools: &[ToolSpec],
    silence_ms: u64,
    speak: bool,
    transcribe: Option<&str>,
) -> Value {
    match flavor {
        Flavor::OpenAi => {
            let mut audio_in = Map::new();
            audio_in.insert("format".into(), json!({"type": "audio/pcm", "rate": 24000}));
            audio_in.insert(
                "turn_detection".into(),
                json!({
                    "type": "server_vad",
                    "silence_duration_ms": silence_ms,
                    "create_response": true,
                    "interrupt_response": true,
                }),
            );
            if let Some(model) = transcribe.filter(|m| !m.is_empty()) {
                audio_in.insert("transcription".into(), json!({"model": model}));
            }
            json!({"type": "session.update", "session": {
                "type": "realtime",
                "instructions": system,
                "output_modalities": if speak { ["audio"] } else { ["text"] },
                "audio": {"input": audio_in},
                "tools": tool_json(tools),
                "tool_choice": "auto",
            }})
        }
        Flavor::Qwen => {
            let mut session = Map::new();
            session.insert(
                "modalities".into(),
                if speak {
                    json!(["text", "audio"])
                } else {
                    json!(["text"])
                },
            );
            session.insert("instructions".into(), json!(system));
            session.insert("input_audio_format".into(), json!("pcm16"));
            session.insert(
                "turn_detection".into(),
                json!({"type": "server_vad", "silence_duration_ms": silence_ms}),
            );
            session.insert(
                "input_audio_transcription".into(),
                json!({"model": "gummy-realtime-v1"}),
            );
            if !tools.is_empty() {
                session.insert("tools".into(), json!(tool_json(tools)));
            }
            json!({"type": "session.update", "session": session})
        }
    }
}

/// The realtime WebSocket URL for a REST base URL.
pub fn realtime_url(flavor: Flavor, base_url: &str, model: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    match flavor {
        Flavor::OpenAi => {
            let q: String = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("model", model)
                .finish();
            format!("{ws}/realtime?{q}")
        }
        Flavor::Qwen => format!("{ws}/realtime?model={model}"),
    }
}

/// Which screen images the conversation holds. Crops are relative to the
/// update before them: a crop chain keeps its full screen, and the next
/// full screen replaces the whole chain.
#[derive(Clone, Debug)]
pub struct ImageBook {
    /// Image items kept in the conversation.
    pub keep: usize,
    images: Vec<String>,
    crops_since_full: usize,
    seq: u64,
    pub prefers_crops: bool,
}

impl Default for ImageBook {
    fn default() -> Self {
        Self {
            keep: 2,
            images: Vec::new(),
            crops_since_full: 0,
            seq: 0,
            prefers_crops: true,
        }
    }
}

impl ImageBook {
    /// A new conversation holds no full screen yet.
    pub fn reset(&mut self) {
        self.images.clear();
        self.crops_since_full = 0;
        self.prefers_crops = false;
    }

    /// The messages that add an image item with `content`; None when a crop
    /// cannot be used (no full screen to apply it to, or a crop is not
    /// wanted now).
    pub fn add(&mut self, crop: bool, content: Vec<Value>) -> Option<Vec<Value>> {
        if crop && (self.images.is_empty() || !self.prefers_crops) {
            return None;
        }
        self.seq += 1;
        let item_id = format!("img_{:06}", self.seq);
        let mut out = vec![json!({
            "type": "conversation.item.create",
            "item": {"id": item_id, "type": "message", "role": "user", "content": content},
        })];
        let rebase = self.crops_since_full > 0 && !crop;
        while !self.images.is_empty() && (rebase || self.images.len() >= self.keep) {
            // Retire dependent crops before their base.
            let gone = if rebase {
                self.images.pop()
            } else {
                Some(self.images.remove(0))
            };
            if let Some(id) = gone {
                out.push(json!({"type": "conversation.item.delete", "item_id": id}));
            }
        }
        self.images.push(item_id);
        self.crops_since_full = if crop { self.crops_since_full + 1 } else { 0 };
        self.prefers_crops = self.crops_since_full + 1 < self.keep;
        Some(out)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Inner {
    flavor: Flavor,
    model: String,
    key: String,
    base_url: String,
    silence_ms: u64,
    speak: bool,
    transcribe: Option<String>,
    link: Link,
    tx: mpsc::UnboundedSender<LiveEvent>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<LiveEvent>>>,
    book: Mutex<ImageBook>,
    frames_sent: AtomicU64,
    reader: Mutex<Option<AbortHandle>>,
}

impl Inner {
    async fn read(self: Arc<Self>, mut stream: WsStream) {
        loop {
            let raw = match stream.next().await {
                Some(Ok(Message::Text(t))) => t.to_string(),
                Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                Some(Ok(Message::Close(f))) => {
                    let code = f.map_or(1005, |f| u16::from(f.code));
                    return self.finish(format!("closed ({code})"));
                }
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return self.finish("closed (1006)".into()),
            };
            let Ok(ev) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            for e in events_from(&ev) {
                let _ = self.tx.send(e);
            }
        }
    }

    fn finish(&self, error: String) {
        let _ = self.tx.send(LiveEvent::Error(error));
        let _ = self.tx.send(LiveEvent::Closed);
    }
}

/// OpenAI Realtime or Qwen Omni.
pub struct RealtimeBackend {
    inner: Arc<Inner>,
}

impl RealtimeBackend {
    /// Err without a key.
    pub fn new(
        flavor: Flavor,
        model: &str,
        api_key: Option<String>,
        base_url: &str,
        silence_ms: u64,
        speak: bool,
    ) -> Result<Self, String> {
        let Some(key) = api_key.filter(|k| !k.is_empty()) else {
            return Err(format!("no {} API key (set {})", flavor.vendor(), flavor.key_env()));
        };
        let (default_model, default_base) = match flavor {
            Flavor::OpenAi => (OPENAI_MODEL, OPENAI_BASE_URL),
            Flavor::Qwen => (QWEN_MODEL, QWEN_BASE_URL),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        Ok(Self {
            inner: Arc::new(Inner {
                flavor,
                model: if model.is_empty() { default_model } else { model }.to_string(),
                key,
                base_url: if base_url.is_empty() { default_base } else { base_url }
                    .trim_end_matches('/')
                    .to_string(),
                silence_ms,
                speak,
                transcribe: Some("gpt-4o-mini-transcribe".into()),
                link: Link::new("Realtime", false),
                tx,
                rx: Mutex::new(Some(rx)),
                book: Mutex::new(ImageBook::default()),
                frames_sent: AtomicU64::new(0),
                reader: Mutex::new(None),
            }),
        })
    }

    pub fn url(&self) -> String {
        realtime_url(self.inner.flavor, &self.inner.base_url, &self.inner.model)
    }

    /// Image items kept in the conversation (OpenAI).
    pub fn set_keep_images(&self, n: usize) {
        lock(&self.inner.book).keep = n.max(1);
    }

    pub fn frames_sent(&self) -> u64 {
        self.inner.frames_sent.load(Ordering::SeqCst)
    }

    fn stop_reader(&self) {
        if let Some(h) = lock(&self.inner.reader).take() {
            h.abort();
        }
    }

    async fn send(&self, payload: Value) -> Result<(), String> {
        self.inner.link.send(&payload).await
    }
}

impl Drop for RealtimeBackend {
    fn drop(&mut self) {
        self.stop_reader();
    }
}

impl LiveBackend for RealtimeBackend {
    fn name(&self) -> String {
        format!("{}-realtime:{}", self.inner.flavor.vendor(), self.inner.model)
    }

    fn model(&self) -> String {
        self.inner.model.clone()
    }

    fn max_fps(&self) -> f64 {
        self.inner.flavor.max_fps()
    }

    fn audio_rate(&self) -> u32 {
        self.inner.flavor.audio_rate()
    }

    fn prefers_crops(&self) -> bool {
        self.inner.flavor == Flavor::OpenAi && lock(&self.inner.book).prefers_crops
    }

    fn idle_s(&self) -> f64 {
        self.inner.link.last_send().map_or(0.0, |t| t.elapsed().as_secs_f64())
    }

    fn connect<'a>(&'a self, system: &'a str, tools: &'a [ToolSpec]) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.stop_reader();
            let auth = format!("Bearer {}", self.inner.key);
            let socket = ws::open(&self.url(), &[("Authorization", &auth)]).await?;
            let (sink, stream) = socket.split();
            self.inner.link.set(sink).await;
            let i = &self.inner;
            self.send(session_update(
                i.flavor,
                system,
                tools,
                i.silence_ms,
                i.speak,
                i.transcribe.as_deref(),
            ))
            .await?;
            lock(&i.book).reset();
            let task = tokio::spawn(self.inner.clone().read(stream));
            *lock(&self.inner.reader) = Some(task.abort_handle());
            Ok(())
        })
    }

    fn send_audio<'a>(&'a self, pcm: &'a [u8], rate: u32) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let chunk = resample_pcm16(pcm, rate, self.inner.flavor.audio_rate());
            let audio = base64::engine::general_purpose::STANDARD.encode(&chunk);
            self.send(json!({"type": "input_audio_buffer.append", "audio": audio}))
                .await
        })
    }

    fn send_frame<'a>(&'a self, frame: &'a ScreenFrame, note: &'a str) -> BoxFut<'a, Result<bool, String>> {
        Box::pin(async move {
            if self.inner.flavor == Flavor::Qwen {
                self.send(json!({"type": "input_image_buffer.append", "image": frame.image.b64()}))
                    .await?;
                self.inner.frames_sent.fetch_add(1, Ordering::SeqCst);
                return Ok(true);
            }
            let mut content = vec![json!({"type": "input_image", "image_url": frame.image.data_url()})];
            if !note.is_empty() {
                content.insert(0, json!({"type": "input_text", "text": note}));
            }
            let crop = frame.meta.contains_key("crop");
            let Some(messages) = lock(&self.inner.book).add(crop, content) else {
                return Ok(false);
            };
            for m in messages {
                self.send(m).await?;
            }
            self.inner.frames_sent.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })
    }

    fn send_text<'a>(&'a self, text: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.send(json!({
                "type": "conversation.item.create",
                "item": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
            }))
            .await?;
            self.send(json!({"type": "response.create"})).await
        })
    }

    fn send_tool_result<'a>(
        &'a self,
        call_id: &'a str,
        _name: &'a str,
        result: &'a Value,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            self.send(json!({
                "type": "conversation.item.create",
                "item": {"type": "function_call_output", "call_id": call_id, "output": py_dumps(result)},
            }))
            .await?;
            self.send(json!({"type": "response.create"})).await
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
