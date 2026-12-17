//! `openai-realtime:` / `realtime:` as the planner (providers/openai_realtime.py):
//! one explicit turn per WebSocket, text out.
//!
//! The socket opens, `session.update` sets text output and the instructions
//! (system messages), every other message and every image becomes a
//! `conversation.item.create`, then `response.create` asks for the reply,
//! whose `response.output_text.delta` events are the text deltas.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::ws::{self, py_str};
use crate::{CoordinateSpace, EventStream, Provider, ProviderError, Request, Role, StreamEvent, WireFormat};

pub const DEFAULT_MODEL: &str = "gpt-realtime-2.1";
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// Seconds to wait for each server event.
const RECV_TIMEOUT: Duration = Duration::from_secs(60);

pub struct OpenAiRealtimeProvider {
    name: String,
    pub model: String,
    key: Option<String>,
    base_url: String,
    /// How long to wait for each server event (tests shorten it).
    pub recv_timeout: Duration,
}

impl OpenAiRealtimeProvider {
    pub fn new(model: &str, key: Option<String>, base_url: &str) -> Self {
        let base = if base_url.is_empty() {
            DEFAULT_BASE_URL
        } else {
            base_url
        };
        Self {
            name: format!("openai-realtime:{model}"),
            model: model.to_string(),
            key,
            base_url: base.trim_end_matches('/').to_string(),
            recv_timeout: RECV_TIMEOUT,
        }
    }

    /// `wss://.../realtime?model=...` (only https:// turns into wss://).
    pub fn url(&self) -> String {
        let base = match self.base_url.strip_prefix("https://") {
            Some(rest) => format!("wss://{rest}"),
            None => self.base_url.clone(),
        };
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("model", &self.model)
            .finish();
        format!("{base}/realtime?{query}")
    }
}

/// Every client event of one turn, in order.
pub fn client_events(req: &Request) -> Vec<Value> {
    let mut session = json!({
        "type": "realtime",
        "output_modalities": ["text"],
        "max_output_tokens": req.max_tokens,
        "audio": {
            "input": {
                "turn_detection": null,
                "format": {"type": "audio/pcm", "rate": 24000},
            }
        },
    });
    let instructions: Vec<&str> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.content.as_str())
        .collect();
    if !instructions.is_empty() {
        session["instructions"] = Value::String(instructions.join("\n"));
    }
    let mut out = vec![json!({"type": "session.update", "session": session})];
    for m in req.messages.iter().filter(|m| m.role != Role::System) {
        let kind = if m.role == Role::Assistant {
            "output_text"
        } else {
            "input_text"
        };
        out.push(json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": m.role.as_str(),
                "content": [{"type": kind, "text": m.content}],
            },
        }));
    }
    for frame in &req.images {
        out.push(json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_image", "image_url": frame.data_url()}],
            },
        }));
    }
    out.push(json!({"type": "response.create"}));
    out
}

/// What one server event means for the turn.
#[derive(Debug, PartialEq)]
pub enum Step {
    Text(String),
    Done,
    Skip,
}

pub fn server_event(event: &Value) -> Result<Step, ProviderError> {
    match event.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => {
            let delta = event.get("delta").map(py_str).unwrap_or_default();
            Ok(if delta.is_empty() {
                Step::Skip
            } else {
                Step::Text(delta)
            })
        }
        Some("error") => {
            let code = event.get("error").and_then(|e| e.get("code")).unwrap_or(&Value::Null);
            Err(ProviderError::Failed(format!("Realtime error: {}", py_str(code))))
        }
        Some("response.done") => {
            let status = event
                .get("response")
                .and_then(|r| r.get("status"))
                .unwrap_or(&Value::Null);
            if status.as_str() == Some("completed") {
                Ok(Step::Done)
            } else {
                Err(ProviderError::Failed(format!("Realtime response: {}", py_str(status))))
            }
        }
        _ => Ok(Step::Skip),
    }
}

fn failed(text: impl Into<String>) -> ProviderError {
    ProviderError::Failed(text.into())
}

impl Provider for OpenAiRealtimeProvider {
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
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }

    fn stream(&self, req: Request) -> EventStream {
        let Some(key) = self.key.clone().filter(|k| !k.is_empty()) else {
            let err = failed("no OpenAI API key (set OPENAI_API_KEY)");
            return Box::pin(futures_util::stream::once(async move { Err(err) }));
        };
        let url = self.url();
        let timeout = self.recv_timeout;
        Box::pin(async_stream::try_stream! {
            let auth = format!("Bearer {key}");
            let ws = ws::open(&url, &[("Authorization", auth.as_str())])
                .await
                .map_err(|e| failed(format!("Realtime connect failed: {}", crate::redact::redact(&e, std::slice::from_ref(&key)))))?;
            yield StreamEvent::Headers;
            let (mut sink, mut source) = ws.split();
            for event in client_events(&req) {
                sink.send(WsMessage::text(event.to_string()))
                    .await
                    .map_err(|e| failed(format!("Realtime send failed: {}", ws::ws_error(&e))))?;
            }
            loop {
                let next = tokio::time::timeout(timeout, source.next())
                    .await
                    .map_err(|_| failed("Realtime receive timed out"))?;
                let text = match next {
                    Some(Ok(WsMessage::Text(t))) => t.to_string(),
                    Some(Ok(WsMessage::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                    Some(Ok(WsMessage::Close(_))) | None => Err(failed("Realtime WebSocket closed"))?,
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => Err(failed(format!("Realtime WebSocket closed ({})", ws::ws_error(&e))))?,
                };
                let event: Value = serde_json::from_str(&text)
                    .map_err(|_| failed("Realtime sent a message that is not JSON"))?;
                match server_event(&event)? {
                    Step::Text(t) => yield StreamEvent::Text(t),
                    Step::Done => break,
                    Step::Skip => {}
                }
            }
            let _ = sink.close().await;
        })
    }
}
