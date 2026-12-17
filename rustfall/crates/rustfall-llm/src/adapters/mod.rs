//! The four wire formats, plus the scripted fake provider.
//!
//! [`HttpProvider`] is every real provider: a wire format, a base URL, an
//! optional key and a few vendor quirks ([`ChatQuirks`]). Payload builders are
//! pure functions so tests can compare them with the Python adapters.

pub mod anthropic;
pub mod chat;
pub mod computer_use;
pub mod fake;
pub mod gemini;
pub mod gemini_live;
pub mod openai_realtime;
pub mod responses;

use futures_util::StreamExt;
use rustfall_config::WireFormat;
use serde_json::Value;

use crate::http::{SseItem, sse_post};
use crate::{CoordinateSpace, EventStream, Provider, ProviderError, Request, StreamEvent};

/// Vendor differences inside the OpenAI Chat Completions format.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatQuirks {
    /// Ollama: turn thinking off (`reasoning_effort: none`, `think: false`)
    /// so thinking models answer with command lines fast.
    pub think_off: bool,
    /// Sent as `reasoning_effort` when set (config `reasoning_effort`).
    pub reasoning_effort: String,
    /// OpenRouter: `reasoning.enabled = false`, usage included, x-title.
    pub openrouter: bool,
    /// DeepSeek: `thinking.type = disabled`.
    pub deepseek: bool,
    /// A key is required (hosted services); local servers take none.
    pub key_required: bool,
}

pub struct HttpProvider {
    pub name: String,
    pub vendor: String,
    pub model: String,
    pub format: WireFormat,
    pub base_url: String,
    pub key: Option<String>,
    /// The env var to name in a "no key" error.
    pub key_hint: String,
    pub space: CoordinateSpace,
    pub vision: bool,
    pub quirks: ChatQuirks,
    /// Gemini: thinking config to send, dropped after an HTTP 400.
    pub gemini_thinking: Option<Value>,
}

impl HttpProvider {
    fn secrets(&self) -> Vec<String> {
        self.key.iter().cloned().collect()
    }

    fn missing_key(&self) -> Option<ProviderError> {
        let required = match self.format {
            WireFormat::OpenAiChat => self.quirks.key_required,
            _ => true,
        };
        (required && self.key.as_deref().is_none_or(str::is_empty))
            .then(|| ProviderError::Failed(format!("no {} API key (set {})", self.vendor, self.key_hint)))
    }
}

impl Provider for HttpProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn format(&self) -> Option<WireFormat> {
        Some(self.format)
    }
    fn base_url(&self) -> &str {
        &self.base_url
    }
    fn supports_images(&self) -> bool {
        self.vision
    }
    fn coordinate_space(&self) -> CoordinateSpace {
        self.space
    }

    fn stream(&self, req: Request) -> EventStream {
        if let Some(err) = self.missing_key() {
            return Box::pin(futures_util::stream::once(async move { Err(err) }));
        }
        if self.base_url.is_empty() {
            let err = ProviderError::Failed(format!("no base URL for {}", self.vendor));
            return Box::pin(futures_util::stream::once(async move { Err(err) }));
        }
        let secrets = self.secrets();
        match self.format {
            WireFormat::OpenAiChat => {
                let (url, headers, payload) = chat::request(self, &req);
                let vendor = self.vendor.clone();
                Box::pin(plain(map_events(sse_post(url, headers, payload, secrets), move |ev| {
                    chat::events(&vendor, ev)
                })))
            }
            WireFormat::OpenAiResponses => {
                let (url, headers, payload) = responses::request(self, &req);
                Box::pin(require_end(
                    map_events(sse_post(url, headers, payload, secrets), responses::events),
                    "OpenAI Responses",
                ))
            }
            WireFormat::Anthropic => {
                let (url, headers, payload) = anthropic::request(self, &req);
                Box::pin(require_end(
                    map_events(sse_post(url, headers, payload, secrets), anthropic::events),
                    "Anthropic",
                ))
            }
            WireFormat::Gemini => gemini::stream(self, req, secrets),
        }
    }
}

/// Turn SSE items into stream events with a per-format mapper. A mapper
/// returns the events for one JSON object, `Err` to stop, or a terminal marker.
pub enum Mapped {
    Events(Vec<StreamEvent>),
    /// The format's own end-of-reply event.
    End(Vec<StreamEvent>),
}

pub(crate) fn map_events<S, F>(
    items: S,
    mut f: F,
) -> impl futures_util::Stream<Item = Result<(StreamEvent, bool), ProviderError>> + Send
where
    S: futures_util::Stream<Item = Result<SseItem, ProviderError>> + Send,
    F: FnMut(serde_json::Map<String, Value>) -> Result<Mapped, ProviderError> + Send,
{
    async_stream::try_stream! {
        let mut items = std::pin::pin!(items);
        while let Some(item) = items.next().await {
            match item? {
                SseItem::Headers => yield (StreamEvent::Headers, false),
                SseItem::Json(obj) => match f(obj)? {
                    Mapped::Events(evs) => {
                        for ev in evs {
                            yield (ev, false);
                        }
                    }
                    Mapped::End(evs) => {
                        for ev in evs {
                            yield (ev, false);
                        }
                        yield (StreamEvent::Usage { input: None, output: None }, true);
                        return;
                    }
                },
            }
        }
    }
}

/// Drop the end markers: for formats where the stream simply ends.
pub(crate) fn plain(
    s: impl futures_util::Stream<Item = Result<(StreamEvent, bool), ProviderError>> + Send + 'static,
) -> impl futures_util::Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static {
    s.filter_map(|r| async move {
        match r {
            Ok((_, true)) => None,
            Ok((ev, false)) => Some(Ok(ev)),
            Err(e) => Some(Err(e)),
        }
    })
}

/// Formats with an explicit end event: a stream that stops before it is an
/// error (the reply was cut off).
pub(crate) fn require_end(
    s: impl futures_util::Stream<Item = Result<(StreamEvent, bool), ProviderError>> + Send + 'static,
    what: &'static str,
) -> impl futures_util::Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static {
    async_stream::try_stream! {
        let mut s = std::pin::pin!(s);
        while let Some(r) = s.next().await {
            let (ev, end) = r?;
            if end {
                return;
            }
            yield ev;
        }
        Err(ProviderError::Failed(format!("{what} stream ended before the reply was complete")))?;
    }
}

pub(crate) fn u64_at(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}
