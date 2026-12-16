//! Shared types for always-on live sessions (live/base.py).
//!
//! A live backend is one persistent realtime session with a multimodal model:
//! mic audio and screen frames go in continuously, and events come out (user
//! and agent transcripts, agent audio, function calls, barge-in, usage). The
//! [`crate::agent::LiveAgent`] turns function calls into Freefall line commands.

use std::future::Future;
use std::pin::Pin;

use rustfall_brain::screen::ScreenFrame;
use serde_json::{Map, Value};
use tokio::sync::mpsc;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// $ per 1M tokens (paid tier, 2026-12-14): in_text, in_audio, in_image,
/// out_text, out_audio.
pub const PRICES: &[(&str, [f64; 5])] = &[
    ("gemini-4-live", [0.75, 3.00, 1.00, 4.50, 12.00]),
    ("gpt-realtime-2.1", [4.00, 32.00, 5.00, 24.00, 64.00]),
    ("gpt-realtime-2.1-mini", [0.60, 10.00, 0.80, 2.40, 20.00]),
    ("qwen3.8-omni-flash-realtime", [0.23, 0.93, 0.23, 0.70, 1.87]),
    // planner and helper models
    ("gemini-3.5-flash-lite", [0.30, 0.30, 0.30, 2.50, 2.50]),
    ("gemini-3.1-flash-lite", [0.25, 0.50, 0.25, 1.50, 1.50]),
    ("gpt-6-luna", [0.10, 0.10, 0.10, 0.50, 0.50]),
];

/// Token counts by modality, summed over a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub in_text: u64,
    pub in_audio: u64,
    pub in_image: u64,
    pub out_text: u64,
    pub out_audio: u64,
}

impl Usage {
    fn parts(&self) -> [u64; 5] {
        [
            self.in_text,
            self.in_audio,
            self.in_image,
            self.out_text,
            self.out_audio,
        ]
    }

    pub fn add(&mut self, o: &Usage) {
        self.in_text += o.in_text;
        self.in_audio += o.in_audio;
        self.in_image += o.in_image;
        self.out_text += o.out_text;
        self.out_audio += o.out_audio;
    }

    /// Dollars at `model`'s prices; 0 for an unknown model.
    pub fn cost(&self, model: &str) -> f64 {
        let Some((_, p)) = PRICES.iter().find(|(m, _)| *m == model) else {
            return 0.0;
        };
        self.parts()
            .iter()
            .zip(p)
            .map(|(n, price)| *n as f64 * price)
            .sum::<f64>()
            / 1e6
    }

    pub fn total(&self) -> u64 {
        self.parts().iter().sum()
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "in_text": self.in_text,
            "in_audio": self.in_audio,
            "in_image": self.in_image,
            "out_text": self.out_text,
            "out_audio": self.out_audio,
        })
    }
}

/// One thing that happened in the live session.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveEvent {
    /// What the user said; `final` ends the utterance.
    TranscriptIn {
        text: String,
        final_: bool,
    },
    /// A piece of the model's reply text.
    TranscriptOut(String),
    /// The model's voice, PCM16 24 kHz.
    AudioOut(Vec<u8>),
    ToolCall {
        call_id: String,
        name: String,
        args: Map<String, Value>,
    },
    /// The model withdrew these calls (barge-in).
    ToolCancel(Vec<String>),
    /// The user talked over the reply: what was said so far is dropped.
    Interrupted,
    /// The user started or stopped speaking.
    Activity(bool),
    TurnComplete,
    Usage(Usage),
    Error(String),
    Closed,
}

/// A tool the live model may call: name, description, JSON schema.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

/// One persistent realtime session with a model.
pub trait LiveBackend: Send + Sync {
    /// "gemini-live:gemini-4-live".
    fn name(&self) -> String;
    fn model(&self) -> String;
    /// Frames per second the provider accepts.
    fn max_fps(&self) -> f64;
    /// PCM16 sample rate the provider wants (audio is resampled to it).
    fn audio_rate(&self) -> u32;
    /// Each image is a separate, costly item: send changed regions.
    fn prefers_crops(&self) -> bool {
        false
    }
    /// Seconds since the provider last got anything (keep-alive frames).
    fn idle_s(&self) -> f64 {
        0.0
    }
    fn connect<'a>(&'a self, system: &'a str, tools: &'a [ToolSpec]) -> BoxFut<'a, Result<(), String>>;
    fn send_audio<'a>(&'a self, pcm: &'a [u8], rate: u32) -> BoxFut<'a, Result<(), String>>;
    /// False when the provider skipped the frame (pacing).
    fn send_frame<'a>(&'a self, frame: &'a ScreenFrame, note: &'a str) -> BoxFut<'a, Result<bool, String>>;
    fn send_text<'a>(&'a self, text: &'a str) -> BoxFut<'a, Result<(), String>>;
    fn send_tool_result<'a>(
        &'a self,
        call_id: &'a str,
        name: &'a str,
        result: &'a Value,
    ) -> BoxFut<'a, Result<(), String>>;
    /// The event stream; there is one, taken once. It ends after `Closed`.
    fn events(&self) -> Option<mpsc::UnboundedReceiver<LiveEvent>>;
    fn close(&self) -> BoxFut<'_, ()>;
    /// For tests: the concrete backend.
    fn as_any(&self) -> &dyn std::any::Any;
}

/// Linear resample of mono PCM16LE. Cheap and good enough for speech.
pub fn resample_pcm16(pcm: &[u8], src: u32, dst: u32) -> Vec<u8> {
    if src == dst || pcm.is_empty() {
        return pcm.to_vec();
    }
    let (chunks, _) = pcm.as_chunks::<2>();
    let a: Vec<i16> = chunks.iter().map(|c| i16::from_le_bytes(*c)).collect();
    let n = a.len();
    // int(n * dst / src): Python divides as floats.
    let m = (((n as u64 * u64::from(dst)) as f64 / f64::from(src)) as usize).max(1);
    let ratio = f64::from(src) / f64::from(dst);
    let mut out = Vec::with_capacity(2 * m);
    for i in 0..m {
        let x = i as f64 * ratio;
        let j = x as usize;
        let f = x - j as f64;
        let last = a.last().copied().unwrap_or(0);
        let s0 = if j < n { a[j] } else { last };
        let s1 = if j + 1 < n { a[j + 1] } else { s0 };
        let v = (f64::from(s0) + (f64::from(s1) - f64::from(s0)) * f) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Cheap energy check on PCM16LE: RMS of every 4th sample of the first
/// 100 ms, over full scale.
pub fn voiced(pcm: &[u8], threshold: f64) -> bool {
    let even = &pcm[..pcm.len() / 2 * 2];
    let head = &even[..even.len().min(4800)];
    let (chunks, _) = head.as_chunks::<2>();
    let picked: Vec<f64> = chunks
        .iter()
        .step_by(4)
        .map(|c| f64::from(i16::from_le_bytes(*c)))
        .collect();
    if picked.is_empty() {
        return false;
    }
    let mean = picked.iter().map(|x| x * x).sum::<f64>() / picked.len() as f64;
    mean.sqrt() / 32768.0 > threshold
}

/// The default threshold of [`voiced`].
pub const VOICE_THRESHOLD: f64 = 0.01;
