//! Rustfall model layer, ported from `src/freefall/providers/`.
//!
//! A provider streams plain text. The brain parses complete command lines out
//! of that text while the model is still writing, so adapters yield text
//! deltas as soon as they arrive and never buffer the whole reply.
//!
//! There is no difference between "official" and "local" providers here.
//! Every provider is a wire format ([`WireFormat`]) plus a base URL, an
//! optional key and a coordinate convention. `ollama:`, `lmstudio:`, `vllm:`
//! and `openai-compatible:` are presets of the OpenAI Chat Completions format,
//! and any server can be added in config with `[providers.NAME]`.

pub mod accounts;
pub mod adapters;
pub mod catalog;
pub mod chatgpt;
pub mod frame;
pub mod http;
pub mod keys;
pub mod models;
pub mod probe;
pub mod pyre;
pub mod redact;
#[rustfmt::skip]
mod redact_rules;
pub mod registry;
pub mod sse;
pub mod ws;

use std::pin::Pin;

use futures_util::Stream;

pub use frame::Frame;
pub use registry::get_provider;
pub use rustfall_config::WireFormat;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// One chat message. `content` is plain text; images travel separately.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: text.into(),
        }
    }
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: text.into(),
        }
    }
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: text.into(),
        }
    }
}

/// What one planner call sends.
#[derive(Clone, Debug)]
pub struct Request {
    pub messages: Vec<Message>,
    /// Attached to the last user message.
    pub images: Vec<Frame>,
    pub max_tokens: u32,
}

/// How the planner writes X Y.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinateSpace {
    /// Pixels of the attached screenshot.
    Pixels,
    /// A 0-1000 grid over the screenshot (Gemini, Qwen3-VL, DeepSeek).
    Norm1000,
}

impl CoordinateSpace {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pixels => "pixels",
            Self::Norm1000 => "norm1000",
        }
    }
}

/// Convention by model id, for adapters that serve many vendors' models
/// (commands.py `model_space`). Qwen3-VL uses relative coordinates, Qwen2.5-VL
/// pixels.
pub fn model_space(model: &str) -> CoordinateSpace {
    let model = model.to_lowercase();
    let name = model.rsplit('/').next().unwrap_or(&model);
    if let Some(rest) = name.strip_prefix("qwen3-vl")
        && (rest.is_empty() || rest.starts_with(':') || rest.starts_with('-'))
    {
        return CoordinateSpace::Norm1000;
    }
    if model.contains("gemini") {
        CoordinateSpace::Norm1000
    } else {
        CoordinateSpace::Pixels
    }
}

/// One event of a streamed reply.
#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    /// Response headers arrived: transport is done, inference starts.
    Headers,
    /// A non-empty text delta.
    Text(String),
    /// Token counts, when the server reports them.
    Usage { input: Option<u64>, output: Option<u64> },
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// HTTP or protocol error. Messages never contain the API key.
    #[error("{0}")]
    Failed(String),
    /// The provider cannot be built (unknown vendor, missing model, bad URL).
    #[error("{0}")]
    Config(String),
}

/// How a provider talks, for `doctor` and dry runs: its wire format, or
/// what stands in for one.
pub fn format_label(p: &dyn Provider) -> &'static str {
    if let Some(f) = p.format() {
        return f.as_str();
    }
    let name = p.name();
    if name.starts_with("chatgpt:") {
        "Codex CLI"
    } else if name.starts_with("openai-realtime:") {
        "OpenAI Realtime WebSocket"
    } else if name.starts_with("gemini-live:") {
        "Gemini Live WebSocket"
    } else {
        "scripted"
    }
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

/// The contract every model adapter keeps.
pub trait Provider: Send + Sync {
    /// "ollama:qwen2.5vl:7b".
    fn name(&self) -> &str;
    fn format(&self) -> Option<WireFormat>;
    fn base_url(&self) -> &str;
    fn supports_images(&self) -> bool;
    fn coordinate_space(&self) -> CoordinateSpace;
    fn stream(&self, req: Request) -> EventStream;
    /// Get ready before the first request (the ChatGPT plan starts its
    /// Codex app-server). Nothing about the screen is sent. Most providers
    /// have nothing to do.
    fn warm(&self) -> futures_util::future::BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async { Ok(()) })
    }
}
