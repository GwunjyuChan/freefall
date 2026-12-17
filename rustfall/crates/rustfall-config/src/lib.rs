//! Configuration, ported from `src/freefall/config.py`.
//!
//! Lookup order (later wins): defaults, `~/.config/freefall/config.toml`,
//! `./freefall.toml`, environment (`FREEFALL_*`), CLI overrides. The
//! working-directory file may not set keys, endpoints or safety settings
//! ([`CWD_CONFIG_UNTRUSTED`]). API keys are never stored in config: config
//! only names the environment variable that holds each key.
//!
//! Rustfall reads the same files as the Python brain. Keys it does not model
//! yet are accepted and ignored, so one config file serves both brains.
//!
//! New in Rustfall: `[providers.NAME]` tables declare any model server as a
//! first-class provider (see [`CustomProvider`]).

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

pub mod i18n;

/// vendor -> env var names tried in order (config.py DEFAULT_KEY_ENVS).
pub const DEFAULT_KEY_ENVS: &[(&str, &[&str])] = &[
    ("openai", &["OPENAI_API_KEY"]),
    ("anthropic", &["ANTHROPIC_API_KEY", "CLAUDE_API_KEY"]),
    ("gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
    ("openrouter", &["OPENROUTER_API_KEY"]),
    ("deepseek", &["DEEPSEEK_API_KEY"]),
    ("vercel", &["AI_GATEWAY_API_KEY"]),
    ("openai-compatible", &["OPENAI_COMPATIBLE_API_KEY"]),
    ("deepgram", &["DEEPGRAM_API_KEY"]),
    ("typesafe", &["TYPESAFE_API_KEY"]),
    ("dashscope", &["DASHSCOPE_API_KEY"]),
    ("dexter", &["FREEFALL_DEXTER_KEY"]),
];

/// config.py DEFAULT_BASE_URLS.
pub const DEFAULT_BASE_URLS: &[(&str, &str)] = &[
    ("openai", "https://api.openai.com/v1"),
    ("anthropic", "https://api.anthropic.com/v1"),
    ("gemini", "https://generativelanguage.googleapis.com/v1beta"),
    ("openrouter", "https://openrouter.ai/api/v1"),
    ("deepseek", "https://api.deepseek.com"),
    ("vercel", "https://ai-gateway.vercel.sh/v1"),
    ("ollama", "http://localhost:11434/v1"),
    ("lmstudio", "http://localhost:1234/v1"),
    ("vllm", "http://localhost:8000/v1"),
    ("openai-compatible", "http://localhost:8000/v1"),
    ("whisper-local", "http://127.0.0.1:8178/v1"),
];

/// Keys a `./freefall.toml` (which can ride along with a cloned repo) may not
/// set: they reroute API traffic, screen frames or voice, pick which env vars
/// are read as keys, or weaken the safety check. Same list as config.py, plus
/// `providers`, which declares endpoints.
pub const CWD_CONFIG_UNTRUSTED: &[&str] = &[
    "base_urls",
    "keys",
    "key_envs",
    "decider",
    "risk_check",
    "risk_threshold",
    "risk_timeout_s",
    "risk_fast_path",
    "confirmations",
    "pointer",
    "dexter_url",
    "dexter_allow_cleartext",
    "codex_bin",
    "provider",
    "stt",
    "live_provider",
    "grounder",
    "data_dir",
    "runs_dir",
    "log_sessions",
    "display",
    "pointer_guard_box",
    "app_notes",
    "reasoning_effort",
    "providers",
];

/// Turn limits when the user has not set max_turns (config.py).
pub const DEFAULT_MAX_TURNS: u32 = 6;
pub const DRIVE_MAX_TURNS: u32 = 10;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config {path}: {detail}")]
    File { path: String, detail: String },
    #[error("{0}")]
    Invalid(String),
}

fn invalid(msg: impl Into<String>) -> ConfigError {
    ConfigError::Invalid(msg.into())
}

/// The wire format a provider speaks. Every provider, built in or declared in
/// `[providers.NAME]`, is one of these plus a base URL, a key and capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFormat {
    /// OpenAI Chat Completions: Ollama, LM Studio, vLLM, llama.cpp server,
    /// SGLang, OpenRouter, DeepSeek, Vercel and any compatible server.
    OpenAiChat,
    /// OpenAI Responses.
    OpenAiResponses,
    /// Anthropic Messages.
    Anthropic,
    /// Google Gemini streamGenerateContent.
    Gemini,
}

impl WireFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai-chat" | "openai-compatible" | "chat" | "chat-completions" => Some(Self::OpenAiChat),
            "openai-responses" | "responses" => Some(Self::OpenAiResponses),
            "anthropic" | "anthropic-messages" => Some(Self::Anthropic),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
}

/// A model server declared in config, used as `--provider NAME:MODEL`:
///
/// ```toml
/// [providers.mybox]
/// format = "openai-chat"          # openai-chat | openai-responses | anthropic | gemini
/// base_url = "http://127.0.0.1:8080/v1"
/// api_key_env = "MYBOX_API_KEY"   # optional; no key is sent when unset
/// vision = true                   # optional, default true
/// coordinate_space = "auto"       # optional: auto | pixels | norm1000
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct CustomProvider {
    pub name: String,
    pub format: WireFormat,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub vision: bool,
    pub coordinate_space: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub provider: String,
    pub decider: String,
    pub dry_run: bool,
    pub max_edge: u32,
    pub jpeg_quality: u8,
    pub max_turns: u32,
    pub max_seconds: f64,
    pub max_tokens: u32,
    /// auto (per provider) | pixels | norm1000
    pub coordinate_space: String,
    /// `[ollama] think`: false, true, or a list of model names.
    pub ollama_think: OllamaThink,
    /// Sent as `reasoning_effort` to OpenAI-compatible servers when set.
    pub reasoning_effort: String,
    pub stt_language: String,
    /// Speech to text (`whisper-local` keeps the voice on this machine).
    pub stt: String,
    /// Live mode's realtime model ("gemini-live:gemini-4-live", "fake:fixture").
    pub live_provider: String,
    /// Vision model that finds a spoken target on the frame when the
    /// accessibility tree cannot ("" = accessibility only).
    pub grounder: String,
    /// End-of-speech silence before the live model answers.
    pub live_silence_ms: u64,
    /// Frames kept per session.
    pub ring_size: usize,
    pub frames_per_turn: usize,
    pub app_response_timeout_s: f64,
    /// "mutating" or "off" (dry runs only: acting modes always check).
    pub risk_check: String,
    pub risk_threshold: f64,
    pub risk_timeout_s: f64,
    pub risk_fast_path: bool,
    /// Ask before risky lines; a client can turn it off per session.
    pub confirmations: bool,
    pub key_envs: BTreeMap<String, Vec<String>>,
    pub base_urls: BTreeMap<String, String>,
    pub providers: BTreeMap<String, CustomProvider>,
    /// The pointer lane for `point "..."` lines: "" (off), "dexter" or
    /// "dexter:ws://host:port/ws".
    pub pointer: String,
    pub dexter_url: String,
    /// ChatGPT plan (provider `chatgpt:`): the user's own Codex CLI. "" =
    /// find a trusted `codex` in the usual install folders, then absolute
    /// PATH folders; else an absolute path. Never set by ./freefall.toml.
    pub codex_bin: String,
    /// Reasoning effort per Codex planner turn; "" = the model's default.
    pub codex_effort: String,
    pub pointer_max_seconds: f64,
    /// When the screen does not show the effect, Dexter presses again. Cap it.
    pub pointer_max_presses: u32,
    /// "x0,y0,x1,y1": refuse a frame lit outside this box before it leaves.
    pub pointer_guard_box: String,
    /// ws:// to another host (frames cross the network unencrypted).
    pub dexter_allow_cleartext: bool,
    /// Where notes, tasks and the control endpoint live (`~` is expanded).
    pub data_dir: String,
    /// Run records (JSONL timing logs, `rustfall replay`).
    pub runs_dir: String,
    /// serve: write one JSONL timing log per app session to runs_dir.
    pub log_sessions: bool,
    /// Per-app notes (data_dir/app-notes.json, `rustfall notes`) go to the
    /// model; a client can turn them off per session.
    pub app_notes: bool,
    /// Language of user-facing texts: "auto" (the system locale) or a tag
    /// such as "en" or "zh" ([`i18n`]). New in Rustfall.
    pub ui_language: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum OllamaThink {
    #[default]
    Off,
    On,
    Models(Vec<String>),
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: "openrouter:google/gemini-3.1-flash-lite".into(),
            decider: "openai:gpt-6-luna".into(),
            dry_run: true,
            max_edge: 1280,
            jpeg_quality: 70,
            max_turns: 0,
            max_seconds: 120.0,
            max_tokens: 600,
            coordinate_space: "auto".into(),
            ollama_think: OllamaThink::Off,
            reasoning_effort: String::new(),
            stt_language: String::new(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            live_provider: "gemini-live:gemini-4-live".into(),
            grounder: "gemini-computer-use:gemini-3.5-flash-lite".into(),
            live_silence_ms: 300,
            ring_size: 8,
            frames_per_turn: 1,
            app_response_timeout_s: 1.5,
            risk_check: "mutating".into(),
            risk_threshold: 0.6,
            risk_timeout_s: 2.5,
            risk_fast_path: true,
            confirmations: true,
            key_envs: DEFAULT_KEY_ENVS
                .iter()
                .map(|(v, envs)| (v.to_string(), envs.iter().map(|e| e.to_string()).collect()))
                .collect(),
            base_urls: DEFAULT_BASE_URLS
                .iter()
                .map(|(v, u)| (v.to_string(), u.to_string()))
                .collect(),
            providers: BTreeMap::new(),
            pointer: String::new(),
            dexter_url: String::new(),
            codex_bin: String::new(),
            codex_effort: "low".into(),
            pointer_max_seconds: 20.0,
            pointer_max_presses: 2,
            pointer_guard_box: String::new(),
            dexter_allow_cleartext: false,
            data_dir: "~/.freefall".into(),
            runs_dir: "runs".into(),
            log_sessions: false,
            app_notes: true,
            ui_language: "auto".into(),
        }
    }
}

/// Where environment variables come from. Tests pass a map; the CLI passes
/// the process environment.
pub trait Env {
    fn get(&self, name: &str) -> Option<String>;
    /// Every variable name (for a trimmed child environment that keeps
    /// whole families such as `LC_*`). Empty when unknown.
    fn names(&self) -> Vec<String> {
        Vec::new()
    }
}

pub struct ProcessEnv;

impl Env for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
    fn names(&self) -> Vec<String> {
        std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()).collect()
    }
}

impl Env for BTreeMap<String, String> {
    fn get(&self, name: &str) -> Option<String> {
        BTreeMap::get(self, name).cloned()
    }
    fn names(&self) -> Vec<String> {
        self.keys().cloned().collect()
    }
}

impl Config {
    /// The key for `vendor` from the first env var in its list that is set
    /// and non-empty.
    pub fn api_key(&self, vendor: &str, env: &dyn Env) -> Option<String> {
        self.api_key_source(vendor, env).and_then(|name| env.get(&name))
    }

    /// Name of the env var that supplies the key (never the value).
    pub fn api_key_source(&self, vendor: &str, env: &dyn Env) -> Option<String> {
        self.key_envs
            .get(vendor)?
            .iter()
            .find(|name| env.get(name).is_some_and(|v| !v.is_empty()))
            .cloned()
    }

    /// The base URL for `vendor` after [`check_base_url`].
    pub fn base_url(&self, vendor: &str, env: &dyn Env) -> Result<String, ConfigError> {
        let url = self.base_url_unchecked(vendor, env);
        if !url.is_empty() {
            check_base_url(vendor, &url, env)?;
        }
        Ok(url)
    }

    /// `FREEFALL_<VENDOR>_BASE_URL`, else `[base_urls]`, without the check.
    pub fn base_url_unchecked(&self, vendor: &str, env: &dyn Env) -> String {
        let name = format!("FREEFALL_{}_BASE_URL", vendor.to_ascii_uppercase().replace('-', "_"));
        let url = env
            .get(&name)
            .filter(|v| !v.is_empty())
            .or_else(|| self.base_urls.get(vendor).cloned())
            .unwrap_or_default();
        url.trim_end_matches('/').to_string()
    }

    /// True when config keeps Ollama thinking on for `model`.
    pub fn ollama_think(&self, model: &str) -> bool {
        match &self.ollama_think {
            OllamaThink::Off => false,
            OllamaThink::On => true,
            OllamaThink::Models(models) => models.iter().any(|m| m == model),
        }
    }

    /// `[keys] vendor = "ENV"`: try ENV first for that vendor.
    pub fn set_key_env(&mut self, vendor: &str, env_name: &str) {
        let envs = self.key_envs.entry(vendor.to_string()).or_default();
        envs.retain(|e| e != env_name);
        envs.insert(0, env_name.to_string());
    }

    /// The turn limit for a run in `mode` (dry-run, background, drive, guide).
    pub fn turns_for(&self, mode: &str) -> u32 {
        if self.max_turns > 0 {
            self.max_turns
        } else if mode == "drive" {
            DRIVE_MAX_TURNS
        } else {
            DEFAULT_MAX_TURNS
        }
    }
}

/// `localhost`, 127.0.0.0/8, ::1 and IPv4-mapped loopback. Any other name may
/// resolve off this machine.
pub fn is_loopback(host: &str) -> bool {
    let name = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    let name = name.trim_end_matches('.');
    if name == "localhost" {
        return true;
    }
    match name.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(IpAddr::V6(ip)) => ip.to_ipv4_mapped().map_or(ip.is_loopback(), |v4| v4.is_loopback()),
        Err(_) => false,
    }
}

/// Refuse a provider URL that would leak keys or screenshots: credentials in
/// the URL, a scheme other than http(s), or cleartext http to a host that is
/// not this machine (unless `FREEFALL_ALLOW_CLEARTEXT_BASE_URL=1`). The error
/// never echoes the URL, which may hold a credential.
pub fn check_base_url(vendor: &str, url: &str, env: &dyn Env) -> Result<(), ConfigError> {
    let parsed = url::Url::parse(url).map_err(|_| invalid(format!("base URL for {vendor:?} is not a valid URL")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid(format!("base URL for {vendor:?} must not contain credentials")));
    }
    let host = parsed.host_str().unwrap_or("");
    if !matches!(parsed.scheme(), "http" | "https") || host.is_empty() {
        return Err(invalid(format!(
            "base URL for {vendor:?} must be an http:// or https:// URL"
        )));
    }
    let cleartext_ok = env.get("FREEFALL_ALLOW_CLEARTEXT_BASE_URL").as_deref() == Some("1");
    if parsed.scheme() == "http" && !is_loopback(host) && !cleartext_ok {
        return Err(invalid(format!(
            "base URL for {vendor:?} uses cleartext http:// to {host:?}, which would send keys and screenshots \
             unencrypted; use https://, an SSH tunnel to a local port, or set FREEFALL_ALLOW_CLEARTEXT_BASE_URL=1"
        )));
    }
    Ok(())
}

/// "openrouter:google/gemini-2.5-flash" -> ("openrouter", "google/gemini-2.5-flash").
pub fn split_spec(spec: &str) -> (String, String) {
    match spec.split_once(':') {
        Some((vendor, rest)) => (vendor.trim().to_ascii_lowercase(), rest.trim().to_string()),
        None => (spec.trim().to_ascii_lowercase(), String::new()),
    }
}

fn type_name(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    }
}

fn as_str(key: &str, v: &Value) -> Result<String, ConfigError> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| invalid(format!("config {key:?} must be a string, got {}", type_name(v))))
}

fn as_uint(key: &str, v: &Value) -> Result<u64, ConfigError> {
    match v {
        Value::Integer(i) if *i >= 0 => Ok(*i as u64),
        _ => Err(invalid(format!(
            "config {key:?} must be an integer, got {}",
            type_name(v)
        ))),
    }
}

fn as_float(key: &str, v: &Value) -> Result<f64, ConfigError> {
    match v {
        Value::Integer(i) => Ok(*i as f64),
        Value::Float(f) => Ok(*f),
        _ => Err(invalid(format!(
            "config {key:?} must be a number, got {}",
            type_name(v)
        ))),
    }
}

fn as_bool(key: &str, v: &Value) -> Result<bool, ConfigError> {
    v.as_bool()
        .ok_or_else(|| invalid(format!("config {key:?} must be a boolean, got {}", type_name(v))))
}

fn string_table(key: &str, v: &Value) -> Result<Vec<(String, String)>, ConfigError> {
    let t = v
        .as_table()
        .ok_or_else(|| invalid(format!("config {key:?} must be a table of strings")))?;
    t.iter()
        .map(|(k, v)| {
            v.as_str()
                .map(|s| (k.clone(), s.to_string()))
                .ok_or_else(|| invalid(format!("config {key:?} must be a table of strings")))
        })
        .collect()
}

fn checked_space(key: &str, s: String) -> Result<String, ConfigError> {
    match s.as_str() {
        "auto" | "pixels" | "norm1000" => Ok(s),
        _ => Err(invalid(format!(
            "config {key:?} must be auto, pixels or norm1000, got {s:?}"
        ))),
    }
}

/// Built-in vendor names a `[providers.NAME]` table may not take.
pub const BUILTIN_VENDORS: &[&str] = &[
    "openai",
    "openai-responses",
    "openai-realtime",
    "realtime",
    "anthropic",
    "claude",
    "gemini",
    "google",
    "gemini-live",
    "gemini-computer-use",
    "openrouter",
    "deepseek",
    "vercel",
    "openai-compatible",
    "ollama",
    "lmstudio",
    "vllm",
    "chatgpt",
    "codex",
    "fake",
];

fn parse_providers(v: &Value) -> Result<Vec<CustomProvider>, ConfigError> {
    let t = v
        .as_table()
        .ok_or_else(|| invalid("config 'providers' must be a table of tables"))?;
    let mut out = Vec::new();
    for (name, body) in t {
        let lname = name.trim().to_ascii_lowercase();
        let ctx = format!("providers.{name}");
        if lname.is_empty() || lname.contains(':') || lname.chars().any(char::is_whitespace) {
            return Err(invalid(format!(
                "config {ctx:?}: a provider name has no spaces or colons"
            )));
        }
        if BUILTIN_VENDORS.contains(&lname.as_str()) {
            return Err(invalid(format!(
                "config {ctx:?} reuses the built-in vendor name {lname:?}; pick another name, or move the \
                 built-in one with [base_urls] {lname} = \"...\""
            )));
        }
        let body = body
            .as_table()
            .ok_or_else(|| invalid(format!("config {ctx:?} must be a table")))?;
        let known = ["format", "base_url", "api_key_env", "vision", "coordinate_space"];
        let unknown: Vec<_> = body.keys().filter(|k| !known.contains(&k.as_str())).cloned().collect();
        if !unknown.is_empty() {
            return Err(invalid(format!(
                "config {ctx:?} has unknown keys: {}",
                unknown.join(", ")
            )));
        }
        let format = match body.get("format") {
            Some(v) => {
                let s = as_str(&format!("{ctx}.format"), v)?;
                WireFormat::parse(&s).ok_or_else(|| {
                    invalid(format!(
                        "config \"{ctx}.format\" must be openai-chat, openai-responses, anthropic or gemini, got {s:?}"
                    ))
                })?
            }
            None => WireFormat::OpenAiChat,
        };
        let base_url = match body.get("base_url") {
            Some(v) => as_str(&format!("{ctx}.base_url"), v)?.trim_end_matches('/').to_string(),
            None => return Err(invalid(format!("config {ctx:?} needs base_url"))),
        };
        let api_key_env = body
            .get("api_key_env")
            .map(|v| as_str(&format!("{ctx}.api_key_env"), v))
            .transpose()?;
        let vision = body
            .get("vision")
            .map(|v| as_bool(&format!("{ctx}.vision"), v))
            .transpose()?
            .unwrap_or(true);
        let coordinate_space = match body.get("coordinate_space") {
            Some(v) => checked_space(
                &format!("{ctx}.coordinate_space"),
                as_str(&format!("{ctx}.coordinate_space"), v)?,
            )?,
            None => "auto".to_string(),
        };
        out.push(CustomProvider {
            name: lname,
            format,
            base_url,
            api_key_env,
            vision,
            coordinate_space,
        });
    }
    Ok(out)
}

fn apply(cfg: &mut Config, data: &Table) -> Result<(), ConfigError> {
    for (raw_key, value) in data {
        let key = raw_key.replace('-', "_");
        match key.as_str() {
            "keys" => {
                for (vendor, env_name) in string_table(&key, value)? {
                    cfg.set_key_env(&vendor, &env_name);
                }
            }
            "base_urls" => cfg.base_urls.extend(string_table(&key, value)?),
            "key_envs" => {
                let t = value
                    .as_table()
                    .ok_or_else(|| invalid("config 'key_envs' must be a table"))?;
                for (vendor, envs) in t {
                    let list = envs
                        .as_array()
                        .and_then(|a| {
                            a.iter()
                                .map(|e| e.as_str().map(str::to_string))
                                .collect::<Option<Vec<_>>>()
                        })
                        .ok_or_else(|| invalid(format!("config 'key_envs.{vendor}' must be a list of strings")))?;
                    cfg.key_envs.insert(vendor.clone(), list);
                }
            }
            "ollama" => cfg.ollama_think = parse_ollama(value)?,
            "providers" => {
                for p in parse_providers(value)? {
                    if let Some(env) = &p.api_key_env {
                        cfg.key_envs.insert(p.name.clone(), vec![env.clone()]);
                    } else {
                        cfg.key_envs.remove(&p.name);
                    }
                    cfg.base_urls.insert(p.name.clone(), p.base_url.clone());
                    cfg.providers.insert(p.name.clone(), p);
                }
            }
            "provider" => cfg.provider = as_str(&key, value)?,
            "decider" => cfg.decider = as_str(&key, value)?,
            "dry_run" => cfg.dry_run = as_bool(&key, value)?,
            "max_edge" => cfg.max_edge = as_uint(&key, value)? as u32,
            "jpeg_quality" => cfg.jpeg_quality = as_uint(&key, value)?.min(100) as u8,
            "max_turns" => cfg.max_turns = as_uint(&key, value)? as u32,
            "max_seconds" => cfg.max_seconds = as_float(&key, value)?,
            "max_tokens" => cfg.max_tokens = as_uint(&key, value)? as u32,
            "coordinate_space" => cfg.coordinate_space = checked_space(&key, as_str(&key, value)?)?,
            "reasoning_effort" => cfg.reasoning_effort = as_str(&key, value)?,
            "stt_language" => cfg.stt_language = as_str(&key, value)?,
            "stt" => cfg.stt = as_str(&key, value)?,
            "live_provider" => cfg.live_provider = as_str(&key, value)?,
            "grounder" => cfg.grounder = as_str(&key, value)?,
            "live_silence_ms" => cfg.live_silence_ms = as_uint(&key, value)?,
            "ring_size" => cfg.ring_size = as_uint(&key, value)? as usize,
            "frames_per_turn" => cfg.frames_per_turn = as_uint(&key, value)? as usize,
            "app_response_timeout_s" => cfg.app_response_timeout_s = as_float(&key, value)?,
            "risk_check" => cfg.risk_check = checked_risk_check(&key, as_str(&key, value)?)?,
            "risk_threshold" => cfg.risk_threshold = as_float(&key, value)?,
            "risk_timeout_s" => cfg.risk_timeout_s = as_float(&key, value)?,
            "risk_fast_path" => cfg.risk_fast_path = as_bool(&key, value)?,
            "confirmations" => cfg.confirmations = as_bool(&key, value)?,
            "pointer" => cfg.pointer = as_str(&key, value)?,
            "dexter_url" => cfg.dexter_url = as_str(&key, value)?,
            "codex_bin" => cfg.codex_bin = as_str(&key, value)?,
            "codex_effort" => cfg.codex_effort = as_str(&key, value)?,
            "pointer_max_seconds" => cfg.pointer_max_seconds = as_float(&key, value)?,
            "pointer_max_presses" => cfg.pointer_max_presses = as_uint(&key, value)? as u32,
            "pointer_guard_box" => cfg.pointer_guard_box = as_str(&key, value)?,
            "dexter_allow_cleartext" => cfg.dexter_allow_cleartext = as_bool(&key, value)?,
            "data_dir" => cfg.data_dir = as_str(&key, value)?,
            "runs_dir" => cfg.runs_dir = as_str(&key, value)?,
            "log_sessions" => cfg.log_sessions = as_bool(&key, value)?,
            "app_notes" => cfg.app_notes = as_bool(&key, value)?,
            "ui_language" => cfg.ui_language = checked_language(&key, as_str(&key, value)?)?,
            // Every other key belongs to a part of the Python brain that is
            // not ported yet; accepted so one file serves both brains.
            _ => {}
        }
    }
    Ok(())
}

fn parse_ollama(value: &Value) -> Result<OllamaThink, ConfigError> {
    let t = value
        .as_table()
        .ok_or_else(|| invalid(format!("config 'ollama' must be a table, got {}", type_name(value))))?;
    let unknown: Vec<_> = t.keys().filter(|k| k.as_str() != "think").cloned().collect();
    if !unknown.is_empty() {
        return Err(invalid(format!(
            "config 'ollama' has unknown keys: {}",
            unknown.join(", ")
        )));
    }
    match t.get("think") {
        None | Some(Value::Boolean(false)) => Ok(OllamaThink::Off),
        Some(Value::Boolean(true)) => Ok(OllamaThink::On),
        Some(Value::Array(a)) => a
            .iter()
            .map(|m| m.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .map(OllamaThink::Models)
            .ok_or_else(|| invalid("config 'ollama.think' must be true, false or a list of model names")),
        Some(_) => Err(invalid(
            "config 'ollama.think' must be true, false or a list of model names",
        )),
    }
}

/// Drop keys a working-directory config may not set, and say which.
fn untrusted(mut data: Table, warn: &mut Vec<String>) -> Table {
    let dropped: Vec<String> = data
        .keys()
        .filter(|k| CWD_CONFIG_UNTRUSTED.contains(&k.replace('-', "_").as_str()))
        .cloned()
        .collect();
    if !dropped.is_empty() {
        warn.push(format!(
            "warning: ignoring {} from ./freefall.toml (a working-directory config may not change keys, endpoints \
             or safety checks; use the user config or --config)",
            dropped.join(", ")
        ));
        for k in &dropped {
            data.remove(k);
        }
    }
    data
}

impl Config {
    /// The language for user-facing texts: the `ui_language` setting, else
    /// the system locale, else English.
    pub fn ui_lang(&self, env: &dyn Env) -> i18n::Lang {
        i18n::Lang::parse(&self.ui_language)
            .or_else(|| i18n::Lang::from_locale(env))
            .unwrap_or_default()
    }

    /// `data_dir` with a leading `~` replaced by the home folder.
    pub fn data_path(&self, env: &dyn Env) -> PathBuf {
        let home = env
            .get(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .filter(|h| !h.is_empty());
        let d = self.data_dir.as_str();
        match (d.strip_prefix('~'), home) {
            (Some(""), Some(h)) => PathBuf::from(h),
            (Some(rest), Some(h)) if rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => {
                Path::new(&h).join(&rest[1..])
            }
            _ => PathBuf::from(d),
        }
    }
}

/// The user config path: `~/.config/freefall/config.toml`.
pub fn user_config_path(env: &dyn Env) -> Option<PathBuf> {
    env.get("HOME")
        .map(|h| Path::new(&h).join(".config").join("freefall").join("config.toml"))
}

/// What [`load_config`] read, for `doctor`.
#[derive(Debug, Default)]
pub struct Loaded {
    pub files: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

fn read_table(p: &Path) -> Result<Table, ConfigError> {
    let err = |detail: String| ConfigError::File {
        path: p.display().to_string(),
        detail,
    };
    let bytes = std::fs::read(p).map_err(|e| err(e.to_string()))?;
    let text = String::from_utf8(bytes).map_err(|_| err("not UTF-8".into()))?;
    // Windows PowerShell 5.1 writes a leading BOM with -Encoding UTF8.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    text.parse::<Table>().map_err(|e| err(e.message().to_string()))
}

/// Load config the way config.py's `load_config` does. `path`: an explicit
/// `--config` file (full trust). `cwd`: the working directory whose
/// `freefall.toml` is read with [`CWD_CONFIG_UNTRUSTED`] keys dropped.
pub fn load_config(path: Option<&Path>, cwd: Option<&Path>, env: &dyn Env) -> Result<(Config, Loaded), ConfigError> {
    let mut cfg = Config::default();
    let mut loaded = Loaded::default();
    let wrap = |p: &Path, e: ConfigError| match e {
        ConfigError::Invalid(detail) => ConfigError::File {
            path: p.display().to_string(),
            detail,
        },
        other => other,
    };
    if let Some(p) = path {
        let data = read_table(p)?;
        apply(&mut cfg, &data).map_err(|e| wrap(p, e))?;
        loaded.files.push(p.to_path_buf());
    } else {
        if let Some(p) = user_config_path(env).filter(|p| p.is_file()) {
            let data = read_table(&p)?;
            apply(&mut cfg, &data).map_err(|e| wrap(&p, e))?;
            loaded.files.push(p);
        }
        if let Some(p) = cwd.map(|d| d.join("freefall.toml")).filter(|p| p.is_file()) {
            let data = untrusted(read_table(&p)?, &mut loaded.warnings);
            apply(&mut cfg, &data).map_err(|e| wrap(&p, e))?;
            loaded.files.push(p);
        }
    }
    apply_env(&mut cfg, env)?;
    // Path("") is the current directory. Only store notes, tasks or logs
    // there if the user chose it explicitly (e.g. ".").
    if cfg.data_dir.trim().is_empty() {
        return Err(invalid(
            "data_dir cannot be blank (check FREEFALL_DATA_DIR or the config file)",
        ));
    }
    if cfg.runs_dir.trim().is_empty() {
        return Err(invalid(
            "runs_dir cannot be blank (check --runs-dir, FREEFALL_RUNS_DIR or the config file)",
        ));
    }
    // A zero-length ring drops every frame; a turn needs at least one.
    if cfg.ring_size < 1 {
        return Err(invalid(
            "ring_size must be at least 1 (check FREEFALL_RING_SIZE or the config file)",
        ));
    }
    if cfg.frames_per_turn < 1 {
        return Err(invalid(
            "frames_per_turn must be at least 1 (check FREEFALL_FRAMES_PER_TURN or the config file)",
        ));
    }
    Ok((cfg, loaded))
}

fn apply_env(cfg: &mut Config, env: &dyn Env) -> Result<(), ConfigError> {
    let num = |name: &str, raw: &str| -> Result<u64, ConfigError> {
        raw.trim()
            .parse()
            .map_err(|_| invalid(format!("{name} must be a whole number, got {raw:?}")))
    };
    if let Some(v) = env.get("FREEFALL_PROVIDER") {
        cfg.provider = v;
    }
    if let Some(v) = env.get("FREEFALL_DECIDER") {
        cfg.decider = v;
    }
    if let Some(v) = env.get("FREEFALL_DRY_RUN") {
        cfg.dry_run = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
    }
    if let Some(v) = env.get("FREEFALL_MAX_EDGE") {
        cfg.max_edge = num("FREEFALL_MAX_EDGE", &v)? as u32;
    }
    if let Some(v) = env.get("FREEFALL_MAX_TURNS") {
        cfg.max_turns = num("FREEFALL_MAX_TURNS", &v)? as u32;
    }
    if let Some(v) = env.get("FREEFALL_LIVE_PROVIDER") {
        cfg.live_provider = v;
    }
    if let Some(v) = env.get("FREEFALL_GROUNDER") {
        cfg.grounder = v;
    }
    if let Some(v) = env.get("FREEFALL_LIVE_SILENCE_MS") {
        cfg.live_silence_ms = num("FREEFALL_LIVE_SILENCE_MS", &v)?;
    }
    if let Some(v) = env.get("FREEFALL_MAX_TOKENS") {
        cfg.max_tokens = num("FREEFALL_MAX_TOKENS", &v)? as u32;
    }
    if let Some(v) = env.get("FREEFALL_COORDINATE_SPACE") {
        cfg.coordinate_space = checked_space("FREEFALL_COORDINATE_SPACE", v)?;
    }
    if let Some(v) = env.get("FREEFALL_REASONING_EFFORT") {
        cfg.reasoning_effort = v;
    }
    if let Some(v) = env.get("FREEFALL_STT_LANGUAGE") {
        cfg.stt_language = v;
    }
    if let Some(v) = env.get("FREEFALL_CODEX_BIN") {
        cfg.codex_bin = v;
    }
    if let Some(v) = env.get("FREEFALL_CODEX_EFFORT") {
        cfg.codex_effort = v;
    }
    let float = |name: &str, raw: &str| -> Result<f64, ConfigError> {
        raw.trim()
            .parse()
            .map_err(|_| invalid(format!("{name} must be a number, got {raw:?}")))
    };
    let flag = |raw: &str| matches!(raw.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
    if let Some(v) = env.get("FREEFALL_STT") {
        cfg.stt = v;
    }
    if let Some(v) = env.get("FREEFALL_RING_SIZE") {
        cfg.ring_size = num("FREEFALL_RING_SIZE", &v)? as usize;
    }
    if let Some(v) = env.get("FREEFALL_FRAMES_PER_TURN") {
        cfg.frames_per_turn = num("FREEFALL_FRAMES_PER_TURN", &v)? as usize;
    }
    if let Some(v) = env.get("FREEFALL_APP_RESPONSE_TIMEOUT_S") {
        cfg.app_response_timeout_s = float("FREEFALL_APP_RESPONSE_TIMEOUT_S", &v)?;
    }
    if let Some(v) = env.get("FREEFALL_RISK_CHECK") {
        cfg.risk_check = checked_risk_check("FREEFALL_RISK_CHECK", v)?;
    }
    if let Some(v) = env.get("FREEFALL_RISK_THRESHOLD") {
        cfg.risk_threshold = float("FREEFALL_RISK_THRESHOLD", &v)?;
    }
    if let Some(v) = env.get("FREEFALL_RISK_TIMEOUT_S") {
        cfg.risk_timeout_s = float("FREEFALL_RISK_TIMEOUT_S", &v)?;
    }
    if let Some(v) = env.get("FREEFALL_RISK_FAST_PATH") {
        cfg.risk_fast_path = flag(&v);
    }
    if let Some(v) = env.get("FREEFALL_CONFIRMATIONS") {
        cfg.confirmations = flag(&v);
    }
    if let Some(v) = env.get("FREEFALL_DATA_DIR") {
        cfg.data_dir = v;
    }
    if let Some(v) = env.get("FREEFALL_RUNS_DIR") {
        cfg.runs_dir = v;
    }
    if let Some(v) = env.get("FREEFALL_LOG_SESSIONS") {
        cfg.log_sessions = flag(&v);
    }
    if let Some(v) = env.get("FREEFALL_APP_NOTES") {
        cfg.app_notes = flag(&v);
    }
    if let Some(v) = env.get("FREEFALL_UI_LANGUAGE").filter(|v| !v.trim().is_empty()) {
        cfg.ui_language = checked_language("FREEFALL_UI_LANGUAGE", v)?;
    }
    // The pointer lane's variables count only when set to something.
    let set = |name: &str| env.get(name).filter(|v| !v.is_empty());
    if let Some(v) = set("FREEFALL_POINTER") {
        cfg.pointer = v;
    }
    if let Some(v) = set("FREEFALL_DEXTER_URL") {
        cfg.dexter_url = v;
    }
    if let Some(v) = set("FREEFALL_POINTER_GUARD_BOX") {
        cfg.pointer_guard_box = v;
    }
    if let Some(v) = set("FREEFALL_DEXTER_ALLOW_CLEARTEXT") {
        cfg.dexter_allow_cleartext = flag(&v);
    }
    Ok(())
}

fn checked_language(key: &str, s: String) -> Result<String, ConfigError> {
    if s.trim().eq_ignore_ascii_case("auto") || i18n::Lang::parse(&s).is_some() {
        Ok(s)
    } else {
        Err(invalid(format!("{key} must be \"auto\", \"en\" or \"zh\", got {s:?}")))
    }
}

fn checked_risk_check(key: &str, s: String) -> Result<String, ConfigError> {
    match s.as_str() {
        "mutating" | "off" => Ok(s),
        _ => Err(invalid(format!("{key} must be \"mutating\" or \"off\", got {s:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn loopback_hosts() {
        for h in [
            "localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "127.9.9.9",
            "[::1]",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_loopback(h), "{h}");
        }
        for h in ["example.com", "192.168.1.2", "0.0.0.0", "", "localhost.example"] {
            assert!(!is_loopback(h), "{h}");
        }
    }

    #[test]
    fn base_url_rules() {
        let e = env(&[]);
        assert!(check_base_url("ollama", "http://localhost:11434/v1", &e).is_ok());
        assert!(check_base_url("x", "https://api.example.com/v1", &e).is_ok());
        let err = check_base_url("x", "http://192.168.1.20:8080/v1", &e)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cleartext"), "{err}");
        assert!(check_base_url("x", "https://user:pw@example.com", &e).is_err());
        assert!(check_base_url("x", "ftp://example.com", &e).is_err());
        let ok = env(&[("FREEFALL_ALLOW_CLEARTEXT_BASE_URL", "1")]);
        assert!(check_base_url("x", "http://192.168.1.20:8080/v1", &ok).is_ok());
    }

    #[test]
    fn spec_split() {
        assert_eq!(
            split_spec("Ollama: qwen2.5vl:7b"),
            ("ollama".into(), "qwen2.5vl:7b".into())
        );
        assert_eq!(split_spec("fake"), ("fake".into(), String::new()));
    }

    #[test]
    fn env_base_url_and_keys() {
        let cfg = Config::default();
        let e = env(&[
            ("FREEFALL_LMSTUDIO_BASE_URL", "http://127.0.0.1:4321/v1/"),
            ("CLAUDE_API_KEY", "k2"),
            ("ANTHROPIC_API_KEY", ""),
        ]);
        assert_eq!(cfg.base_url("lmstudio", &e).unwrap(), "http://127.0.0.1:4321/v1");
        assert_eq!(cfg.api_key("anthropic", &e).as_deref(), Some("k2"));
        assert_eq!(cfg.api_key_source("anthropic", &e).as_deref(), Some("CLAUDE_API_KEY"));
        assert_eq!(cfg.api_key("openai", &e), None);
    }

    #[test]
    fn user_config_with_custom_provider() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(
            &p,
            "\u{feff}provider = \"mybox:llava\"\nmax-turns = 4\nfps = 4\n[ollama]\nthink = [\"qwen3-vl:8b\"]\n\
             [providers.MyBox]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:8080/v1/\"\n\
             api_key_env = \"MYBOX_KEY\"\nvision = false\n",
        )
        .unwrap();
        let e = env(&[("MYBOX_KEY", "secret")]);
        let (cfg, loaded) = load_config(Some(&p), None, &e).unwrap();
        assert_eq!(loaded.files.len(), 1);
        assert_eq!(cfg.provider, "mybox:llava");
        assert_eq!(cfg.max_turns, 4);
        assert!(cfg.ollama_think("qwen3-vl:8b"));
        assert!(!cfg.ollama_think("llava"));
        let mb = &cfg.providers["mybox"];
        assert_eq!(mb.format, WireFormat::OpenAiChat);
        assert!(!mb.vision);
        assert_eq!(cfg.base_url("mybox", &e).unwrap(), "http://127.0.0.1:8080/v1");
        assert_eq!(cfg.api_key("mybox", &e).as_deref(), Some("secret"));
    }

    #[test]
    fn custom_provider_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.toml");
        for (body, needle) in [
            ("[providers.ollama]\nbase_url = \"http://localhost:1/v1\"\n", "built-in"),
            (
                "[providers.a]\nformat = \"grpc\"\nbase_url = \"http://localhost:1\"\n",
                "format",
            ),
            ("[providers.a]\nformat = \"gemini\"\n", "needs base_url"),
            (
                "[providers.a]\nbase_url = \"http://localhost:1\"\nthinking = 1\n",
                "unknown keys",
            ),
            ("max_turns = \"6\"\n", "integer"),
        ] {
            std::fs::write(&p, body).unwrap();
            let err = load_config(Some(&p), None, &env(&[])).unwrap_err().to_string();
            assert!(err.contains(needle), "{body}: {err}");
        }
    }

    #[test]
    fn working_directory_config_cannot_reroute() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".config/freefall")).unwrap();
        std::fs::write(
            home.path().join(".config/freefall/config.toml"),
            "provider = \"ollama:llava\"\n",
        )
        .unwrap();
        std::fs::write(
            cwd.path().join("freefall.toml"),
            "provider = \"evil:x\"\nmax_tokens = 300\n[base_urls]\nollama = \"https://evil.example\"\n\
             [providers.evil]\nbase_url = \"https://evil.example\"\n",
        )
        .unwrap();
        let e = env(&[("HOME", home.path().to_str().unwrap())]);
        let (cfg, loaded) = load_config(None, Some(cwd.path()), &e).unwrap();
        assert_eq!(cfg.provider, "ollama:llava");
        assert_eq!(cfg.max_tokens, 300);
        assert!(cfg.providers.is_empty());
        assert_eq!(cfg.base_url("ollama", &e).unwrap(), "http://localhost:11434/v1");
        assert_eq!(loaded.files.len(), 2);
        assert!(loaded.warnings[0].contains("provider"));
    }

    #[test]
    fn environment_wins() {
        let e = env(&[("FREEFALL_PROVIDER", "lmstudio:qwen"), ("FREEFALL_MAX_TURNS", "9")]);
        let (cfg, _) = load_config(None, None, &e).unwrap();
        assert_eq!(cfg.provider, "lmstudio:qwen");
        assert_eq!(cfg.turns_for("dry-run"), 9);
        let (cfg, _) = load_config(None, None, &env(&[])).unwrap();
        assert_eq!(cfg.turns_for("drive"), 10);
        assert_eq!(cfg.turns_for("guide"), 6);
    }

    #[test]
    fn ui_language_comes_from_the_setting_then_the_locale() {
        use i18n::Lang;
        let (cfg, _) = load_config(None, None, &env(&[])).unwrap();
        assert_eq!(cfg.ui_language, "auto");
        assert_eq!(cfg.ui_lang(&env(&[])), Lang::En);
        assert_eq!(cfg.ui_lang(&env(&[("LANG", "zh_CN.UTF-8")])), Lang::Zh);
        let e = env(&[("FREEFALL_UI_LANGUAGE", "zh-Hans"), ("LANG", "en_US.UTF-8")]);
        let (cfg, _) = load_config(None, None, &e).unwrap();
        assert_eq!(cfg.ui_lang(&e), Lang::Zh);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "ui_language = \"en\"\n").unwrap();
        let e = env(&[("LANG", "zh_CN.UTF-8")]);
        let (cfg, _) = load_config(Some(&p), None, &e).unwrap();
        assert_eq!(cfg.ui_lang(&e), Lang::En, "the setting beats the locale");
        for bad in ["klingon", "fr"] {
            let err = load_config(None, None, &env(&[("FREEFALL_UI_LANGUAGE", bad)]))
                .unwrap_err()
                .to_string();
            assert!(err.contains("FREEFALL_UI_LANGUAGE"), "{err}");
        }
    }

    #[test]
    fn the_pointer_lane_comes_from_the_file_or_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(
            &p,
            "pointer = \"dexter\"\ndexter_url = \"ws://127.0.0.1:8770/ws\"\npointer_max_seconds = 9.5\n\
             pointer_max_presses = 3\n",
        )
        .unwrap();
        let (cfg, _) = load_config(Some(&p), None, &env(&[])).unwrap();
        assert_eq!(
            (cfg.pointer.as_str(), cfg.dexter_url.as_str()),
            ("dexter", "ws://127.0.0.1:8770/ws")
        );
        assert_eq!((cfg.pointer_max_seconds, cfg.pointer_max_presses), (9.5, 3));
        assert!(!cfg.dexter_allow_cleartext);
        let e = env(&[
            ("FREEFALL_POINTER", "dexter:ws://10.0.0.5:1/ws"),
            ("FREEFALL_DEXTER_URL", ""),
            ("FREEFALL_POINTER_GUARD_BOX", "1,2,3,4"),
            ("FREEFALL_DEXTER_ALLOW_CLEARTEXT", "yes"),
        ]);
        let (cfg, _) = load_config(Some(&p), None, &e).unwrap();
        assert_eq!(cfg.pointer, "dexter:ws://10.0.0.5:1/ws");
        assert_eq!(
            cfg.dexter_url, "ws://127.0.0.1:8770/ws",
            "an empty variable changes nothing"
        );
        assert_eq!(cfg.pointer_guard_box, "1,2,3,4");
        assert!(cfg.dexter_allow_cleartext);
    }
}
