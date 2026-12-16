//! Pluggable speech to text (`audio/stt.py`). Specs:
//!
//! ```text
//! openai:<model>             OpenAI /v1/audio/transcriptions (e.g. gpt-4o-mini-transcribe)
//! groq:<model>               any OpenAI-compatible transcription endpoint via base_urls
//! openai-compatible:<model>  a local or self-hosted server; the key is optional
//! gemini:<model>             Gemini generateContent with inline WAV audio
//! whisper-local[:<model>]    a Whisper server on this computer, loopback only:
//!                            the audio never leaves the machine
//! deepseek:asr               DeepSeek /v1/tools/asr (up to 120 s per request)
//! fake:<text>                fixed text (tests)
//! ```
//!
//! The catalog's on-device models (`parakeet:v3`, `canary:180m-flash`,
//! `whisper:small`, `whisper:turbo`) run here with ONNX Runtime
//! ([`crate::local`]).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use base64::Engine;
use rustfall_config::{Config, Env, split_spec};
use serde_json::{Value, json};

use crate::LOCAL_MODELS;

pub const LOCAL_VENDOR: &str = "whisper-local";
/// What Whisper models take; resampling here keeps the server simple.
pub const LOCAL_RATE: u32 = 16_000;
/// whisper.cpp ignores the name; faster-whisper servers want a real one.
pub const LOCAL_DEFAULT_MODEL: &str = "whisper-1";
/// Local OpenAI-compatible servers often run without a key.
pub const KEYLESS_VENDORS: &[&str] = &["openai-compatible"];
const GEMINI_PROMPT: &str =
    "Transcribe this audio verbatim. Return only the spoken words, or an empty string if there is no speech.";

pub fn vendor_label(vendor: &str) -> String {
    match vendor {
        "openai" => "OpenAI",
        "groq" => "Groq",
        "deepseek" => "DeepSeek",
        "gemini" => "Gemini",
        other => other,
    }
    .to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Timeout,
    Connect,
    Network,
}

impl Transport {
    fn of(e: &reqwest::Error) -> Self {
        if e.is_timeout() {
            Transport::Timeout
        } else if e.is_connect() {
            Transport::Connect
        } else {
            Transport::Network
        }
    }

    fn name(self) -> &'static str {
        match self {
            Transport::Timeout => "TimeoutException",
            Transport::Connect => "ConnectError",
            Transport::Network => "TransportError",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SttError {
    /// The configured vendor has no key.
    MissingKey {
        name: String,
        vendor_label: String,
    },
    /// The service takes shorter audio than this. Nothing was sent.
    TooLong {
        vendor_label: String,
        seconds: f64,
        limit_s: f64,
    },
    /// A speech model this brain would run itself; the message is for the user.
    Local(String),
    /// The local speech-to-text URL is not a loopback address.
    LocalUrl(String),
    Http {
        status: u16,
        text: String,
        local: bool,
    },
    Transport(Transport),
    /// No local Whisper server answers.
    LocalUnreachable {
        base: String,
        kind: Transport,
    },
    LocalRedirect(u16),
    Other(String),
}

impl std::fmt::Display for SttError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SttError::MissingKey { name, .. } => write!(f, "no API key for STT {name}"),
            SttError::TooLong {
                vendor_label,
                seconds,
                limit_s,
            } => write!(
                f,
                "{vendor_label} speech-to-text takes at most {limit_s:.0} s at a time; this was {} s, so nothing \
                 was sent",
                seconds.ceil()
            ),
            SttError::Local(m) | SttError::LocalUrl(m) | SttError::Other(m) => f.write_str(m),
            SttError::Http { status, text, local } => {
                write!(f, "{}STT HTTP {status}: {text}", if *local { "local " } else { "" })
            }
            SttError::Transport(t) => f.write_str(t.name()),
            SttError::LocalUnreachable { base, kind } => write!(
                f,
                "no local speech-to-text server answers at {base} ({}). Start it as in the README section Voice \
                 that stays on your Mac, or run: freefall doctor",
                kind.name()
            ),
            SttError::LocalRedirect(s) => {
                write!(f, "local speech-to-text answered with a redirect (HTTP {s}); refused")
            }
        }
    }
}

impl std::error::Error for SttError {}

/// A short reason for a failed transcription (`voice.stt_failure_reason`):
/// a status code or the kind of failure, never the provider's text.
pub fn failure_reason(e: &SttError) -> String {
    match e {
        SttError::Transport(Transport::Timeout) => "timed out".into(),
        SttError::Transport(Transport::Connect) => "no server answered".into(),
        SttError::Transport(Transport::Network) => "network error".into(),
        SttError::Http { status, .. } => format!("HTTP {status}"),
        SttError::MissingKey { .. } => "no API key".into(),
        SttError::TooLong { .. } => "AudioTooLong".into(),
        SttError::Local(_) => "LocalSpeechError".into(),
        SttError::LocalUrl(_) => "LocalURLError".into(),
        _ => "RuntimeError".into(),
    }
}

/// What the app's 40-character overlay says when a transcription failed
/// (`server/session._transcription_error`).
pub fn transcription_error(spec: &str, e: &SttError) -> String {
    if is_local_model(spec) {
        return "On-device speech failed. Try typing.".into();
    }
    // Local Whisper wraps transport errors with the server address.
    let e = match e {
        SttError::LocalUnreachable { kind, .. } => &SttError::Transport(*kind),
        other => other,
    };
    let reason = failure_reason(e);
    if reason.starts_with("HTTP ") {
        return format!("Transcription failed ({reason}).");
    }
    match reason.as_str() {
        "timed out" => "Speech service timed out. Try again.",
        "no server answered" => "Cannot reach the speech service.",
        "network error" => "Speech service connection failed.",
        _ => "Transcription failed. Try typing.",
    }
    .into()
}

pub type SttFuture<'a> = Pin<Box<dyn Future<Output = Result<String, SttError>> + Send + 'a>>;

pub trait Stt: Send + Sync {
    fn name(&self) -> String;
    /// True when every utterance would be refused for want of a key.
    fn key_missing(&self) -> bool {
        false
    }
    /// 16-bit mono PCM at `rate` to text.
    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a>;
    /// Form fields of a transcription request (tests, logs); never the key.
    fn form(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// 16-bit mono PCM as a WAV file.
pub fn pcm_to_wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let len = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Linear resampling of mono PCM16, good enough for speech (`sources.resample`).
pub fn resample(pcm: &[u8], src: u32, dst: u32) -> Vec<u8> {
    if src == dst {
        return pcm.to_vec();
    }
    let s: Vec<i64> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i64::from(i16::from_le_bytes(*b)))
        .collect();
    let n = ((s.len() as u64 * u64::from(dst)) as f64 / f64::from(src)) as usize;
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let pos = ((i as u64) * u64::from(src)) as f64 / f64::from(dst);
        let j = pos as usize;
        let frac = pos - j as f64;
        let a = s.get(j).copied().unwrap_or(0);
        let b = s.get(j + 1).copied().unwrap_or(a);
        let v = (a as f64 + (b - a) as f64 * frac) as i64;
        out.extend_from_slice(&(v as i16).to_le_bytes());
    }
    out
}

/// Seconds of 16-bit mono PCM.
pub fn pcm_seconds(pcm: &[u8], rate: u32) -> f64 {
    if rate > 0 {
        pcm.len() as f64 / (2.0 * f64::from(rate))
    } else {
        0.0
    }
}

/// A speech model the Python brain runs on this computer (`local_speech.is_local`).
pub fn is_local_model(spec: &str) -> bool {
    LOCAL_MODELS.contains(&spec)
}

/// The voice stays on this computer: the loopback Whisper server or a
/// speech model the brain runs itself. Live mode, which streams the mic to
/// its model, is refused then.
pub fn voice_stays_local(cfg: &Config) -> bool {
    split_spec(&cfg.stt).0 == LOCAL_VENDOR || is_local_model(&cfg.stt)
}

/// A multipart/form-data body with text fields and one WAV file.
fn multipart(fields: &[(String, String)], wav: &[u8]) -> (String, Vec<u8>) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let boundary = format!("rustfall-{nanos:032x}");
    let mut body = Vec::new();
    for (k, v) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: \
             audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Python's truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn text_of(body: &[u8]) -> Result<String, SttError> {
    let v: Value = serde_json::from_slice(body).map_err(|e| SttError::Other(format!("bad STT reply: {e}")))?;
    Ok(v.get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string())
}

async fn post(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
    content_type: &str,
    body: Vec<u8>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), Transport> {
    let mut req = client
        .post(url)
        .timeout(timeout)
        .header("content-type", content_type)
        .body(body);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let resp = req.send().await.map_err(|e| Transport::of(&e))?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| Transport::of(&e))?;
    Ok((status, bytes.to_vec()))
}

fn http_error(status: u16, body: &[u8], local: bool) -> SttError {
    let text: String = rustfall_llm::http::safe_error_text(body, &[])
        .chars()
        .take(200)
        .collect();
    SttError::Http { status, text, local }
}

// ------------------------------------------------------------ OpenAI form
pub struct OpenAiTranscription {
    pub model: String,
    pub vendor: String,
    key: Option<String>,
    pub base_url: String,
    pub language: String,
}

impl OpenAiTranscription {
    pub fn new(model: &str, key: Option<String>, base_url: &str, vendor: &str, language: &str) -> Self {
        Self {
            model: model.into(),
            vendor: vendor.into(),
            key,
            base_url: base_url.into(),
            language: rustfall_brain::prompt::normalize_language(language).unwrap_or_default(),
        }
    }

    fn fields(&self) -> Vec<(String, String)> {
        let mut data = vec![
            ("model".to_string(), self.model.clone()),
            ("response_format".into(), "json".into()),
        ];
        if !self.language.is_empty() {
            data.push(("language".into(), self.language.clone()));
        }
        data
    }
}

impl Stt for OpenAiTranscription {
    fn name(&self) -> String {
        format!("{}:{}", self.vendor, self.model)
    }

    fn key_missing(&self) -> bool {
        self.key.as_deref().is_none_or(str::is_empty) && !KEYLESS_VENDORS.contains(&self.vendor.as_str())
    }

    fn form(&self) -> Vec<(String, String)> {
        self.fields()
    }

    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a> {
        Box::pin(async move {
            if self.key_missing() {
                return Err(SttError::MissingKey {
                    name: self.name(),
                    vendor_label: vendor_label(&self.vendor),
                });
            }
            let (ct, body) = multipart(&self.fields(), &pcm_to_wav(pcm, rate));
            let headers: Vec<(&str, String)> = self
                .key
                .iter()
                .filter(|k| !k.is_empty())
                .map(|k| ("authorization", format!("Bearer {k}")))
                .collect();
            let client = rustfall_llm::http::client_for(&self.base_url);
            let url = format!("{}/audio/transcriptions", self.base_url);
            let (status, body) = post(&client, &url, &headers, &ct, body, Duration::from_secs(30))
                .await
                .map_err(SttError::Transport)?;
            if status >= 400 {
                return Err(http_error(status, &body, false));
            }
            text_of(&body)
        })
    }
}

// ------------------------------------------------------------ Gemini
pub struct GeminiTranscription {
    pub model: String,
    key: Option<String>,
    pub base_url: String,
    pub language: String,
}

impl GeminiTranscription {
    pub fn new(model: &str, key: Option<String>, base_url: &str, language: &str) -> Self {
        let model = if model.is_empty() {
            "gemini-3.5-flash-lite"
        } else {
            model
        };
        Self {
            model: model.strip_prefix("models/").unwrap_or(model).into(),
            key,
            base_url: base_url.into(),
            language: rustfall_brain::prompt::normalize_language(language).unwrap_or_default(),
        }
    }

    pub fn prompt(&self) -> String {
        if self.language.is_empty() {
            return GEMINI_PROMPT.into();
        }
        let name = rustfall_brain::prompt::language_name(&self.language).unwrap_or_default();
        format!("The speaker uses {name}. {GEMINI_PROMPT}")
    }

    pub fn payload(&self, wav: &[u8]) -> Value {
        let data = base64::engine::general_purpose::STANDARD.encode(wav);
        json!({
            "contents": [{
                "role": "user",
                "parts": [
                    {"inline_data": {"mime_type": "audio/wav", "data": data}},
                    {"text": self.prompt()},
                ],
            }],
            "generationConfig": {"temperature": 0.0, "maxOutputTokens": 256},
        })
    }
}

impl Stt for GeminiTranscription {
    fn name(&self) -> String {
        format!("gemini:{}", self.model)
    }

    fn key_missing(&self) -> bool {
        self.key.as_deref().is_none_or(str::is_empty)
    }

    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a> {
        Box::pin(async move {
            let Some(key) = self.key.clone().filter(|k| !k.is_empty()) else {
                return Err(SttError::MissingKey {
                    name: self.name(),
                    vendor_label: "Gemini".into(),
                });
            };
            let body = serde_json::to_vec(&self.payload(&pcm_to_wav(pcm, rate))).expect("JSON");
            let client = rustfall_llm::http::client_for(&self.base_url);
            let url = format!("{}/models/{}:generateContent", self.base_url, self.model);
            let headers = [("x-goog-api-key", key)];
            let (status, body) = post(
                &client,
                &url,
                &headers,
                "application/json",
                body,
                Duration::from_secs(30),
            )
            .await
            .map_err(SttError::Transport)?;
            if status >= 400 {
                return Err(http_error(status, &body, false));
            }
            let v: Value = serde_json::from_slice(&body).map_err(|e| SttError::Other(format!("bad STT reply: {e}")))?;
            let mut out = String::new();
            for cand in v.get("candidates").and_then(Value::as_array).into_iter().flatten() {
                let parts = cand.pointer("/content/parts").and_then(Value::as_array);
                for part in parts.into_iter().flatten() {
                    let thought = part.get("thought").is_some_and(truthy);
                    if let Some(t) = part.get("text").and_then(Value::as_str).filter(|t| !t.is_empty())
                        && !thought
                    {
                        out.push_str(t);
                    }
                }
            }
            Ok(out.trim().to_string())
        })
    }
}

// ------------------------------------------------------------ local Whisper
/// The base URL if it points at this computer's loopback interface.
///
/// Only literal 127.0.0.0/8 or ::1 pass: a name such as "localhost" could be
/// pointed elsewhere in /etc/hosts, and anything else would send the audio
/// off the machine.
pub fn loopback_url(raw: &str) -> Result<String, SttError> {
    let repr = rustfall_brain::commands::text::py_repr(raw);
    let wrong_form = || {
        SttError::LocalUrl(format!(
            "local speech-to-text URL must be http://127.0.0.1:PORT/v1, got {repr}"
        ))
    };
    let u = match url::Url::parse(raw) {
        Ok(u) => u,
        // No scheme: httpx reads it as a relative URL without a host.
        Err(url::ParseError::RelativeUrlWithoutBase) => return Err(wrong_form()),
        Err(_) => return Err(SttError::LocalUrl(format!("bad local speech-to-text URL {repr}"))),
    };
    // "http:///v1": the url crate would take "v1" for the host.
    let authority_empty = raw.split_once("://").is_some_and(|(_, rest)| rest.starts_with('/'));
    let host = u.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
    if !matches!(u.scheme(), "http" | "https") || host.is_empty() || authority_empty {
        return Err(wrong_form());
    }
    if !host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
        return Err(SttError::LocalUrl(format!(
            "local speech-to-text must listen on 127.0.0.1 (this Mac only), got host {}",
            rustfall_brain::commands::text::py_repr(&host)
        )));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(SttError::LocalUrl(
            "local speech-to-text URL must not carry a user name or password".into(),
        ));
    }
    let mut s = u.to_string();
    while s.ends_with('/') {
        s.pop();
    }
    Ok(s)
}

/// A client that never uses a proxy (it would carry the audio off the
/// machine) and never follows a redirect.
fn local_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(timeout)
        .user_agent(rustfall_llm::http::USER_AGENT)
        .build()
        .expect("HTTP client builds")
}

/// OpenAI-compatible transcription on a Whisper server bound to loopback.
/// Audio stays on this computer, and no key is sent.
pub struct LocalWhisper {
    inner: OpenAiTranscription,
    pub timeout: Duration,
}

impl LocalWhisper {
    pub fn new(model: &str, base_url: &str, language: &str) -> Result<Self, SttError> {
        let model = if model.is_empty() { LOCAL_DEFAULT_MODEL } else { model };
        Ok(Self {
            inner: OpenAiTranscription::new(model, None, &loopback_url(base_url)?, LOCAL_VENDOR, language),
            timeout: Duration::from_secs(60),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }
}

impl Stt for LocalWhisper {
    fn name(&self) -> String {
        self.inner.name()
    }

    fn form(&self) -> Vec<(String, String)> {
        self.inner.fields()
    }

    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a> {
        Box::pin(async move {
            let wav = pcm_to_wav(&resample(pcm, rate, LOCAL_RATE), LOCAL_RATE);
            let (ct, body) = multipart(&self.inner.fields(), &wav);
            let url = format!("{}/audio/transcriptions", self.inner.base_url);
            let (status, body) = post(&local_client(self.timeout), &url, &[], &ct, body, self.timeout)
                .await
                .map_err(|kind| SttError::LocalUnreachable {
                    base: self.inner.base_url.clone(),
                    kind,
                })?;
            if (300..400).contains(&status) {
                return Err(SttError::LocalRedirect(status));
            }
            if status >= 400 {
                return Err(http_error(status, &body, true));
            }
            text_of(&body)
        })
    }
}

/// Does a local Whisper server answer? Plain words, never an error. A tiny
/// GET (the model list, else the front page); sends no audio.
pub async fn probe_local(base_url: &str, timeout: Duration) -> String {
    let base = match loopback_url(base_url) {
        Ok(b) => b,
        Err(e) => return format!("REFUSED: {e}"),
    };
    let origin = url::Url::parse(&base).map_or(base.clone(), |u| format!("{}/", u.origin().ascii_serialization()));
    let client = local_client(timeout);
    let mut last = 0;
    for url in [format!("{base}/models"), origin] {
        let Ok(r) = client.get(&url).send().await else {
            return format!("not running ({base})");
        };
        let status = r.status().as_u16();
        if (300..400).contains(&status) {
            return format!("REFUSED: {url} redirects elsewhere");
        }
        if status < 400 {
            return format!("answers at {base}");
        }
        last = status;
    }
    format!("answers at {base} (HTTP {last} on GET; transcription not checked)")
}

// ------------------------------------------------------------ DeepSeek
/// The endpoint has no model field and detects the language itself.
pub struct DeepSeekTranscription {
    key: Option<String>,
    pub base_url: String,
}

/// DeepSeek's per-request audio cap.
pub const DEEPSEEK_MAX_SECONDS: f64 = 120.0;

impl Stt for DeepSeekTranscription {
    fn name(&self) -> String {
        "deepseek:asr".into()
    }

    fn key_missing(&self) -> bool {
        self.key.as_deref().is_none_or(str::is_empty)
    }

    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a> {
        Box::pin(async move {
            let Some(key) = self.key.clone().filter(|k| !k.is_empty()) else {
                return Err(SttError::MissingKey {
                    name: self.name(),
                    vendor_label: "DeepSeek".into(),
                });
            };
            // Checked before upload: a longer recording would only come back
            // as an error after leaving the machine.
            let seconds = pcm_seconds(pcm, rate);
            if seconds > DEEPSEEK_MAX_SECONDS {
                return Err(SttError::TooLong {
                    vendor_label: "DeepSeek".into(),
                    seconds,
                    limit_s: DEEPSEEK_MAX_SECONDS,
                });
            }
            let (ct, body) = multipart(&[], &pcm_to_wav(pcm, rate));
            let client = rustfall_llm::http::client_for(&self.base_url);
            let url = format!("{}/v1/tools/asr", self.base_url);
            let headers = [("authorization", format!("Bearer {key}"))];
            let (status, body) = post(&client, &url, &headers, &ct, body, Duration::from_secs(30))
                .await
                .map_err(SttError::Transport)?;
            if status >= 400 {
                return Err(http_error(status, &body, false));
            }
            text_of(&body)
        })
    }
}

// ------------------------------------------------------------ the rest
/// Partial transcripts grow with audio length, like a real recognizer.
pub struct FakeStt {
    pub text: String,
}

impl Stt for FakeStt {
    fn name(&self) -> String {
        "fake".into()
    }

    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a> {
        Box::pin(async move {
            let words: Vec<&str> = self.text.split_whitespace().collect();
            let secs = pcm.len() as f64 / 2.0 / f64::from(rate);
            let n = 1.max(words.len().min((secs * 3.0) as usize));
            Ok(words.iter().take(n).copied().collect::<Vec<_>>().join(" "))
        })
    }
}

/// The environment variables on-device speech reads, copied when the
/// recognizer is made (the model loads later, on a worker thread).
const LOCAL_ENV: &[&str] = &[
    "FREEFALL_MODELS_DIR",
    "FREEFALL_ONNXRUNTIME",
    "ORT_DYLIB_PATH",
    "FREEFALL_SPEECH_LANGUAGE",
    "LANG",
    "HOME",
    "USERPROFILE",
];

/// A speech model from the catalog, run on this computer by ONNX Runtime
/// ([`crate::local`]). Nothing leaves the machine.
pub struct LocalModel {
    pub spec: String,
    /// The spoken language setting, normalized; used when the model knows it.
    pub language_hint: String,
    env: std::collections::BTreeMap<String, String>,
}

impl LocalModel {
    pub fn new(spec: &str, language: &str, env: &dyn Env) -> LocalModel {
        LocalModel {
            spec: spec.to_string(),
            language_hint: rustfall_brain::prompt::normalize_language(language).unwrap_or_default(),
            env: LOCAL_ENV
                .iter()
                .filter_map(|k| env.get(k).map(|v| (k.to_string(), v)))
                .collect(),
        }
    }

    /// Load the model in the background, so the first utterance does not
    /// wait; nothing happens if it cannot run (the first utterance says why).
    pub fn preload(&self) {
        if crate::local::problem(&self.spec, &self.env).is_some() {
            return;
        }
        let (spec, env) = (self.spec.clone(), self.env.clone());
        let _ = std::thread::Builder::new()
            .name("speech-model".into())
            .spawn(move || crate::local::run(&spec, None, "", &env));
    }
}

impl Stt for LocalModel {
    fn name(&self) -> String {
        self.spec.clone()
    }

    fn transcribe<'a>(&'a self, pcm: &'a [u8], rate: u32) -> SttFuture<'a> {
        let (spec, hint, env, pcm) = (
            self.spec.clone(),
            self.language_hint.clone(),
            self.env.clone(),
            pcm.to_vec(),
        );
        Box::pin(async move {
            let job = tokio::task::spawn_blocking(move || crate::local::run(&spec, Some((&pcm, rate)), &hint, &env));
            match job.await {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(crate::local::LocalError::Problem(why))) => Err(SttError::Local(why)),
                Ok(Err(crate::local::LocalError::Failed(why))) => Err(SttError::Other(why)),
                Err(e) => Err(SttError::Other(format!("on-device speech stopped: {e}"))),
            }
        })
    }
}

pub fn make_stt(spec: &str, cfg: &Config, env: &dyn Env) -> Result<Box<dyn Stt>, SttError> {
    let (vendor, model) = split_spec(spec);
    let language = cfg.stt_language.as_str();
    let base = |v: &str| cfg.base_url(v, env).map_err(|e| SttError::Other(e.to_string()));
    Ok(match vendor.as_str() {
        "fake" => Box::new(FakeStt { text: model }),
        LOCAL_VENDOR => Box::new(LocalWhisper::new(
            &model,
            &cfg.base_url_unchecked(LOCAL_VENDOR, env),
            language,
        )?),
        "openai" | "groq" | "openai-compatible" => Box::new(OpenAiTranscription::new(
            &model,
            cfg.api_key(&vendor, env),
            &base(&vendor)?,
            &vendor,
            language,
        )),
        "deepseek" => Box::new(DeepSeekTranscription {
            key: cfg.api_key("deepseek", env),
            base_url: base("deepseek")?,
        }),
        _ if is_local_model(spec) => Box::new(LocalModel::new(spec, language, env)),
        "gemini" => Box::new(GeminiTranscription::new(
            &model,
            cfg.api_key("gemini", env),
            &base("gemini")?,
            language,
        )),
        _ => {
            return Err(SttError::Other(format!(
                "unknown STT {}",
                rustfall_brain::commands::text::py_repr(spec)
            )));
        }
    })
}
