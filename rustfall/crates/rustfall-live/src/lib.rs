//! Live mode (src/freefall/live/): one always-on realtime session (voice +
//! screen) that acts through Freefall line commands.
//!
//! - [`base`]: the backend contract, events, usage and prices, audio helpers
//! - [`agent`]: [`agent::LiveAgent`], the tools (act, find, check, say, draw,
//!   task) and frame pacing; the session it runs in is an [`agent::LiveHost`]
//! - [`resolve`]: spoken targets to points (AX tree, choice question, grounder)
//! - [`fake`]: the scripted backend for tests and offline runs
//! - [`gemini`]: Gemini Live (video at 1 fps, session resumption)
//! - [`openai`]: OpenAI Realtime and Qwen Omni (still images, crops)
//! - [`ws`]: provider WebSockets through the system proxy

pub mod agent;
pub mod base;
pub mod fake;
pub mod gemini;
pub mod openai;
pub mod resolve;
pub use rustfall_llm::ws;

use std::sync::Arc;

use rustfall_config::{Config, Env, split_spec};

pub use agent::{LiveAgent, LiveHost};
pub use base::{LiveBackend, LiveEvent, Usage};

pub const DEFAULT_LIVE: &str = "gemini-live:gemini-4-live";

/// Live vendor names and the module of the Python brain each one means.
pub const LIVE_VENDORS: &[(&str, &str)] = &[
    ("gemini-live", "gemini"),
    ("gemini", "gemini"),
    ("openai-realtime", "openai"),
    ("realtime", "openai"),
    ("openai", "openai"),
    ("qwen", "qwen"),
    ("qwen-omni", "qwen"),
    ("dashscope", "qwen"),
    ("fake", "fake"),
];

/// The backend for a live spec ("gemini-live:gemini-4-live", "fake:fixture");
/// `silence_ms` of quiet ends an utterance. Err without the vendor's key.
pub fn make_backend(spec: &str, cfg: &Config, env: &dyn Env, silence_ms: u64) -> Result<Arc<dyn LiveBackend>, String> {
    let spec = if spec.is_empty() { DEFAULT_LIVE } else { spec };
    let (vendor, model) = split_spec(spec);
    let Some((_, module)) = LIVE_VENDORS.iter().find(|(v, _)| *v == vendor) else {
        let mut known: Vec<&str> = LIVE_VENDORS.iter().map(|(v, _)| *v).collect();
        known.sort_unstable();
        return Err(format!(
            "ValueError: unknown live provider '{vendor}'; known: {}",
            known.join(", ")
        ));
    };
    let base_url = |v: &str| cfg.base_url(v, env).map_err(|e| e.to_string());
    match *module {
        "fake" => Ok(Arc::new(fake::FakeLiveBackend::new(&model, None, silence_ms, 0.0))),
        "gemini" => Ok(Arc::new(gemini::GeminiLiveBackend::new(
            &model,
            cfg.api_key("gemini", env),
            &base_url("gemini")?,
            gemini::SessionConfig::live(Some(silence_ms)),
        )?)),
        "openai" => Ok(Arc::new(openai::RealtimeBackend::new(
            openai::Flavor::OpenAi,
            &model,
            cfg.api_key("openai", env),
            &base_url("openai")?,
            silence_ms,
            false,
        )?)),
        _ => Ok(Arc::new(openai::RealtimeBackend::new(
            openai::Flavor::Qwen,
            &model,
            cfg.api_key("dashscope", env),
            &base_url("dashscope")?,
            silence_ms,
            false,
        )?)),
    }
}
