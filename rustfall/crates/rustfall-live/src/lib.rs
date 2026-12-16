//! Live mode (src/freefall/live/): one always-on realtime session (voice +
//! screen) that acts through Freefall line commands.
//!
//! - [`base`]: the backend contract, events, usage and prices, audio helpers
//! - [`agent`]: [`agent::LiveAgent`], the tools (act, find, check, say, draw,
//!   task) and frame pacing; the session it runs in is an [`agent::LiveHost`]
//! - [`resolve`]: spoken targets to points (AX tree, choice question, grounder)
//! - [`fake`]: the scripted backend for tests and offline runs
//!
//! The realtime providers (Gemini Live, OpenAI Realtime, Qwen Omni) come next.

pub mod agent;
pub mod base;
pub mod fake;
pub mod resolve;

use std::sync::Arc;

use rustfall_config::split_spec;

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

/// The backend for a live spec ("fake:fixture"); `silence_ms` of quiet ends
/// an utterance.
pub fn make_backend(spec: &str, silence_ms: u64) -> Result<Arc<dyn LiveBackend>, String> {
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
    match *module {
        "fake" => Ok(Arc::new(fake::FakeLiveBackend::new(&model, None, silence_ms, 0.0))),
        _ => Err(format!(
            "Live with {vendor} is not in Rustfall yet: use fake:fixture to try Live offline, or `freefall serve`"
        )),
    }
}
