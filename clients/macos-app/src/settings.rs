//! The app's settings, kept as one JSON file
//! (`~/Library/Application Support/Freefall/rust-app.json`).
//!
//! The model is any provider the brain knows plus any model name: local
//! servers (Ollama, LM Studio, vLLM, any OpenAI-compatible server, each with
//! its own address) or cloud APIs. Nothing here limits local use to one
//! server or one model, unlike the Swift app's single "Local" (Ollama) entry.

use std::path::{Path, PathBuf};

use freefall_client_core::protocol::Mode;
use serde::{Deserialize, Serialize};

use crate::i18n::LangChoice;

/// A provider the app offers: the brain's vendor prefix, whether it runs on
/// this Mac, its key variable (cloud) and a default model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Provider {
    pub vendor: &'static str,
    pub name: &'static str,
    pub local: bool,
    pub key_env: Option<&'static str>,
    pub default_model: &'static str,
    /// The address the brain uses when none is set (local servers only).
    pub default_base_url: Option<&'static str>,
}

pub const PROVIDERS: &[Provider] = &[
    Provider {
        vendor: "ollama",
        name: "Ollama",
        local: true,
        key_env: None,
        default_model: "qwen2.5vl:7b",
        default_base_url: Some("http://localhost:11434/v1"),
    },
    Provider {
        vendor: "lmstudio",
        name: "LM Studio",
        local: true,
        key_env: None,
        default_model: "qwen2.5-vl-7b-instruct",
        default_base_url: Some("http://localhost:1234/v1"),
    },
    Provider {
        vendor: "vllm",
        name: "vLLM",
        local: true,
        key_env: None,
        default_model: "Qwen/Qwen2.5-VL-7B-Instruct",
        default_base_url: Some("http://localhost:8000/v1"),
    },
    Provider {
        vendor: "openai-compatible",
        name: "OpenAI-compatible server",
        local: true,
        key_env: None,
        default_model: "local-model",
        default_base_url: Some("http://localhost:8000/v1"),
    },
    Provider {
        vendor: "openrouter",
        name: "OpenRouter",
        local: false,
        key_env: Some("OPENROUTER_API_KEY"),
        default_model: "google/gemini-3.1-flash-lite",
        default_base_url: None,
    },
    Provider {
        vendor: "openai",
        name: "OpenAI",
        local: false,
        key_env: Some("OPENAI_API_KEY"),
        default_model: "gpt-6-luna",
        default_base_url: None,
    },
    Provider {
        vendor: "anthropic",
        name: "Anthropic",
        local: false,
        key_env: Some("ANTHROPIC_API_KEY"),
        default_model: "claude-haiku-5-5",
        default_base_url: None,
    },
    Provider {
        vendor: "gemini",
        name: "Gemini",
        local: false,
        key_env: Some("GEMINI_API_KEY"),
        default_model: "gemini-3.1-flash-lite",
        default_base_url: None,
    },
    Provider {
        vendor: "deepseek",
        name: "DeepSeek",
        local: false,
        key_env: Some("DEEPSEEK_API_KEY"),
        default_model: "deepseek-flash",
        default_base_url: None,
    },
    Provider {
        vendor: "fake",
        name: "Demo (scripted, no model)",
        local: true,
        key_env: None,
        default_model: "demo",
        default_base_url: None,
    },
];

pub fn provider(vendor: &str) -> &'static Provider {
    PROVIDERS.iter().find(|p| p.vendor == vendor).unwrap_or(&PROVIDERS[0])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AppMode {
    #[default]
    #[serde(rename = "dry-run")]
    DryRun,
    #[serde(rename = "guide")]
    Guide,
    #[serde(rename = "background")]
    Background,
}

impl AppMode {
    pub fn mode(self) -> Mode {
        match self {
            AppMode::DryRun => Mode::DryRun,
            AppMode::Guide => Mode::Guide,
            AppMode::Background => Mode::Background,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub vendor: String,
    /// Per vendor, so switching back keeps what the user typed.
    pub models: Vec<(String, String)>,
    pub base_urls: Vec<(String, String)>,
    pub mode: AppMode,
    /// Private mode: only this app's windows are captured (name, bundle id or pid:N).
    pub private_app: String,
    pub language: LangChoice,
    /// A brain the user runs themselves (`ws://…`); empty: the app starts its own.
    pub brain_url: String,
    /// The hold-to-talk shortcut ("ctrl+space"); empty: picked for this Mac.
    pub talk: String,
    /// Speech to text for push to talk (`--stt`); empty: the brain's default.
    pub stt: String,
    /// The permission guide was shown once.
    pub onboarded: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            vendor: "ollama".into(),
            models: Vec::new(),
            base_urls: Vec::new(),
            mode: AppMode::DryRun,
            private_app: String::new(),
            language: LangChoice::System,
            brain_url: String::new(),
            talk: String::new(),
            stt: String::new(),
            onboarded: false,
        }
    }
}

fn lookup<'a>(list: &'a [(String, String)], key: &str) -> Option<&'a str> {
    list.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn put(list: &mut Vec<(String, String)>, key: &str, value: &str) {
    list.retain(|(k, _)| k != key);
    if !value.is_empty() {
        list.push((key.to_string(), value.to_string()));
    }
}

/// A model name the brain can take after `vendor:`. It becomes one argument,
/// so it can never be a flag or hold whitespace.
pub fn check_model(model: &str) -> Result<String, crate::i18n::Text> {
    let m = model.trim();
    if m.is_empty() || m.starts_with('-') || m.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(crate::i18n::Text::BadModel);
    }
    Ok(m.to_string())
}

/// A speech model spec for `--stt`: empty (the brain's default) or one word.
pub fn check_stt(spec: &str) -> Result<String, crate::i18n::Text> {
    let s = spec.trim();
    if s.starts_with('-') || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(crate::i18n::Text::BadSpeech);
    }
    Ok(s.to_string())
}

pub fn check_base_url(url: &str) -> Result<String, crate::i18n::Text> {
    let u = url.trim();
    let rest = u.strip_prefix("http://").or_else(|| u.strip_prefix("https://"));
    match rest {
        Some(r) if !r.is_empty() && !u.chars().any(|c| c.is_whitespace() || c.is_control()) => Ok(u.to_string()),
        _ => Err(crate::i18n::Text::BadUrl),
    }
}

impl Settings {
    pub fn provider(&self) -> &'static Provider {
        provider(&self.vendor)
    }

    pub fn model(&self) -> String {
        lookup(&self.models, &self.vendor)
            .map(str::to_string)
            .unwrap_or_else(|| self.provider().default_model.to_string())
    }

    pub fn set_model(&mut self, model: &str) -> Result<(), crate::i18n::Text> {
        let m = check_model(model)?;
        let vendor = self.vendor.clone();
        put(&mut self.models, &vendor, &m);
        Ok(())
    }

    /// The address the user set for this vendor, if any.
    pub fn base_url(&self) -> Option<&str> {
        lookup(&self.base_urls, &self.vendor)
    }

    pub fn set_base_url(&mut self, url: &str) -> Result<(), crate::i18n::Text> {
        let vendor = self.vendor.clone();
        if url.trim().is_empty() {
            put(&mut self.base_urls, &vendor, "");
            return Ok(());
        }
        let u = check_base_url(url)?;
        put(&mut self.base_urls, &vendor, &u);
        Ok(())
    }

    /// `--provider` for `rustfall serve`, e.g. `lmstudio:qwen2.5-vl-7b-instruct`.
    pub fn provider_spec(&self) -> String {
        format!("{}:{}", self.provider().vendor, self.model())
    }

    /// Environment for the brain: the base URL of the chosen vendor
    /// (`FREEFALL_<VENDOR>_BASE_URL`), when the user set one.
    pub fn brain_env(&self) -> Vec<(String, String)> {
        match self.base_url() {
            Some(u) => vec![(
                format!(
                    "FREEFALL_{}_BASE_URL",
                    self.provider().vendor.to_ascii_uppercase().replace('-', "_")
                ),
                u.to_string(),
            )],
            None => Vec::new(),
        }
    }

    /// The key variable the chosen cloud provider needs and the environment
    /// lacks; None for local servers.
    /// The keys the brain needs for these settings: the model's, and the
    /// speech-to-text service's when it is one of the cloud providers.
    pub fn needed_keys(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = self.provider().key_env.into_iter().collect();
        let stt_vendor = self.stt.trim().split(':').next().unwrap_or_default();
        if let Some(k) = PROVIDERS
            .iter()
            .find(|p| p.vendor == stt_vendor)
            .and_then(|p| p.key_env)
            && !out.contains(&k)
        {
            out.push(k);
        }
        out
    }

    pub fn missing_key(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<&'static str> {
        let k = self.provider().key_env?;
        match env(k) {
            Some(v) if !v.trim().is_empty() => None,
            _ => Some(k),
        }
    }

    /// The mode a session really gets: the scripted demo never acts, and
    /// background mode needs one shared app (it acts only there).
    pub fn effective_mode(&self) -> AppMode {
        if self.vendor == "fake" && self.mode == AppMode::Background {
            return AppMode::DryRun;
        }
        if self.mode == AppMode::Background && self.private_app.trim().is_empty() {
            return AppMode::DryRun;
        }
        self.mode
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("settings: {e}"))?;
        }
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| format!("settings: {e}"))?;
        std::fs::write(&tmp, text).map_err(|e| format!("settings: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("settings: {e}"))
    }
}

/// `~/Library/Application Support/Freefall/rust-app.json`.
pub fn default_path(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Freefall/rust-app.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Text;

    #[test]
    fn any_local_server_and_any_model() {
        let mut s = Settings::default();
        assert_eq!(s.provider_spec(), "ollama:qwen2.5vl:7b");
        s.vendor = "lmstudio".into();
        s.set_model("qwen3-vl-30b-a3b").unwrap();
        s.set_base_url("http://127.0.0.1:4321/v1").unwrap();
        assert_eq!(s.provider_spec(), "lmstudio:qwen3-vl-30b-a3b");
        assert_eq!(
            s.brain_env(),
            vec![("FREEFALL_LMSTUDIO_BASE_URL".into(), "http://127.0.0.1:4321/v1".into())]
        );
        s.vendor = "openai-compatible".into();
        s.set_base_url("http://192.168.1.9:8080/v1").unwrap();
        assert_eq!(s.brain_env()[0].0, "FREEFALL_OPENAI_COMPATIBLE_BASE_URL");
        s.vendor = "lmstudio".into();
        assert_eq!(s.model(), "qwen3-vl-30b-a3b", "each vendor keeps its own model");
        assert!(s.missing_key(&|_| None).is_none(), "local servers need no key");
        s.set_base_url("").unwrap();
        assert!(s.brain_env().is_empty());
    }

    #[test]
    fn names_can_not_become_flags() {
        let mut s = Settings::default();
        assert_eq!(s.set_model("--decider x"), Err(Text::BadModel));
        assert_eq!(s.set_model(" "), Err(Text::BadModel));
        assert_eq!(s.set_model("a b"), Err(Text::BadModel));
        assert_eq!(s.set_base_url("file:///etc"), Err(Text::BadUrl));
        assert_eq!(s.set_base_url("http://"), Err(Text::BadUrl));
        assert_eq!(s.provider_spec(), "ollama:qwen2.5vl:7b");
    }

    #[test]
    fn cloud_keys_modes_and_files() {
        let mut s = Settings {
            vendor: "anthropic".into(),
            ..Default::default()
        };
        assert_eq!(s.missing_key(&|_| None), Some("ANTHROPIC_API_KEY"));
        assert_eq!(s.missing_key(&|_| Some("k".into())), None);
        s.mode = AppMode::Background;
        assert_eq!(s.effective_mode(), AppMode::DryRun, "background needs a shared app");
        s.private_app = "TextEdit".into();
        assert_eq!(s.effective_mode(), AppMode::Background);
        s.vendor = "fake".into();
        assert_eq!(s.effective_mode(), AppMode::DryRun, "the demo never acts");
        assert_eq!(provider("nope").vendor, "ollama");
        let dir = std::env::temp_dir().join(format!("ff-app-settings-{}", std::process::id()));
        let path = default_path(&dir);
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
