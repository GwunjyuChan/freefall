//! "vendor:model" -> provider (providers/__init__.py), plus `[providers.NAME]`
//! from config: any server, with any model name, as a first-class provider.

use rustfall_config::{Config, Env, WireFormat, split_spec};

use crate::adapters::computer_use::ComputerUseProvider;
use crate::adapters::fake::FakeProvider;
use crate::adapters::gemini::default_thinking;
use crate::adapters::gemini_live::GeminiLiveProvider;
use crate::adapters::openai_realtime::OpenAiRealtimeProvider;
use crate::adapters::{ChatQuirks, HttpProvider};
use crate::chatgpt::ChatGptProvider;
use crate::{CoordinateSpace, Provider, ProviderError, model_space};

pub const OLLAMA_PORT: u16 = 11434;

/// Every vendor name `get_provider` takes, built in.
pub const VENDORS: &[&str] = &[
    "anthropic",
    "chatgpt",
    "claude",
    "codex",
    "deepseek",
    "fake",
    "gemini",
    "gemini-computer-use",
    "gemini-live",
    "google",
    "lmstudio",
    "ollama",
    "openai",
    "openai-compatible",
    "openai-realtime",
    "openai-responses",
    "openrouter",
    "realtime",
    "vercel",
    "vllm",
];

/// The `ollama:` spec, or any compatible spec at Ollama's port on this machine.
pub fn is_ollama(vendor: &str, base_url: &str) -> bool {
    if vendor == "ollama" {
        return true;
    }
    url::Url::parse(base_url)
        .map(|u| u.port() == Some(OLLAMA_PORT) && u.host_str().is_some_and(rustfall_config::is_loopback))
        .unwrap_or(false)
}

fn cfg_err(e: impl ToString) -> ProviderError {
    ProviderError::Config(e.to_string())
}

/// The wire format and key/base-URL vendor a built-in or configured vendor
/// uses; None for unknown vendors.
pub fn resolve_vendor(vendor: &str, cfg: &Config) -> Option<(WireFormat, String)> {
    if let Some(p) = cfg.providers.get(vendor) {
        return Some((p.format, vendor.to_string()));
    }
    let (format, key_vendor) = match vendor {
        "openai" | "openai-responses" => (WireFormat::OpenAiResponses, "openai"),
        "anthropic" | "claude" => (WireFormat::Anthropic, "anthropic"),
        "gemini" | "google" | "gemini-computer-use" => (WireFormat::Gemini, "gemini"),
        "openrouter" | "deepseek" | "vercel" | "openai-compatible" | "ollama" | "lmstudio" | "vllm" => {
            (WireFormat::OpenAiChat, vendor)
        }
        _ => return None,
    };
    Some((format, key_vendor.to_string()))
}

pub fn get_provider(spec: &str, cfg: &Config, env: &dyn Env) -> Result<Box<dyn Provider>, ProviderError> {
    let (vendor, model) = split_spec(spec);
    if vendor == "fake" {
        return Ok(Box::new(FakeProvider::new(&model)));
    }
    if vendor == "gemini-computer-use" {
        // The model may be left out (gemini-4-neon); Gemini's key and base URL.
        let base_url = cfg.base_url("gemini", env).map_err(cfg_err)?;
        return Ok(Box::new(ComputerUseProvider::new(
            &model,
            cfg.api_key("gemini", env),
            &base_url,
        )));
    }
    if vendor == "chatgpt" || vendor == "codex" {
        // chatgpt: = Codex's default model; no key, no base URL.
        return Ok(Box::new(ChatGptProvider::new(&model, cfg, env)));
    }
    if matches!(vendor.as_str(), "openai-realtime" | "realtime" | "gemini-live") {
        if model.is_empty() {
            return Err(cfg_err(format!(
                "provider spec {spec:?} needs a model, e.g. {vendor}:<model>"
            )));
        }
        // Realtime models as the planner, one turn per WebSocket.
        if vendor == "gemini-live" {
            let base_url = cfg.base_url("gemini", env).map_err(cfg_err)?;
            return Ok(Box::new(GeminiLiveProvider::new(
                &model,
                cfg.api_key("gemini", env),
                &base_url,
            )));
        }
        let base_url = cfg.base_url("openai", env).map_err(cfg_err)?;
        return Ok(Box::new(OpenAiRealtimeProvider::new(
            &model,
            cfg.api_key("openai", env),
            &base_url,
        )));
    }
    let Some((format, base_vendor)) = resolve_vendor(&vendor, cfg) else {
        let mut known: Vec<String> = VENDORS.iter().map(|s| s.to_string()).collect();
        known.extend(cfg.providers.keys().cloned());
        known.sort();
        return Err(cfg_err(format!(
            "unknown provider vendor {vendor:?}; known: {} (add your own server with [providers.NAME] in config)",
            known.join(", ")
        )));
    };
    if model.is_empty() {
        return Err(cfg_err(format!(
            "provider spec {spec:?} needs a model, e.g. {vendor}:<model>"
        )));
    }
    let custom = cfg.providers.get(&vendor);
    // Compatible vendors without a key env of their own share openai-compatible's.
    let key_vendor = if custom.is_none() && format == WireFormat::OpenAiChat && !cfg.key_envs.contains_key(&vendor) {
        "openai-compatible".to_string()
    } else {
        base_vendor.clone()
    };
    let base_url = cfg.base_url(&base_vendor, env).map_err(cfg_err)?;
    let key = cfg.api_key(&key_vendor, env);
    let key_hint = cfg
        .key_envs
        .get(&key_vendor)
        .and_then(|e| e.first().cloned())
        .unwrap_or_else(|| format!("[providers.{vendor}] api_key_env"));
    let model = if format == WireFormat::Gemini {
        model.strip_prefix("models/").unwrap_or(&model).to_string()
    } else {
        model
    };
    let default_space = match (vendor.as_str(), format) {
        ("deepseek", _) | (_, WireFormat::Gemini) => CoordinateSpace::Norm1000,
        (_, WireFormat::OpenAiChat) => model_space(&model),
        _ => CoordinateSpace::Pixels,
    };
    let space_setting = match cfg.coordinate_space.as_str() {
        "auto" => custom.map(|c| c.coordinate_space.as_str()).unwrap_or("auto"),
        other => other,
    };
    let space = match space_setting {
        "pixels" => CoordinateSpace::Pixels,
        "norm1000" => CoordinateSpace::Norm1000,
        _ => default_space,
    };
    let mut quirks = ChatQuirks::default();
    if format == WireFormat::OpenAiChat {
        match vendor.as_str() {
            "openrouter" => {
                quirks.openrouter = true;
                quirks.key_required = true;
            }
            "deepseek" => {
                quirks.deepseek = true;
                quirks.key_required = true;
            }
            "vercel" => quirks.key_required = true,
            _ => {
                quirks.think_off = is_ollama(&vendor, &base_url) && !cfg.ollama_think(&model);
                quirks.reasoning_effort = cfg.reasoning_effort.clone();
                // A configured server with a key env set wants its key.
                quirks.key_required = custom.is_some_and(|c| c.api_key_env.is_some());
            }
        }
    }
    let gemini_thinking = if format == WireFormat::Gemini {
        default_thinking(&model)
    } else {
        None
    };
    Ok(Box::new(HttpProvider {
        name: format!("{vendor}:{model}"),
        vendor,
        model,
        format,
        base_url,
        key,
        key_hint,
        space,
        vision: custom.is_none_or(|c| c.vision),
        quirks,
        gemini_thinking,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn local_presets_take_any_model() {
        let cfg = Config::default();
        let e = env(&[]);
        for (spec, url, space) in [
            (
                "ollama:qwen2.5vl:7b",
                "http://localhost:11434/v1",
                CoordinateSpace::Pixels,
            ),
            (
                "ollama:qwen3-vl:8b",
                "http://localhost:11434/v1",
                CoordinateSpace::Norm1000,
            ),
            (
                "lmstudio:google/gemma-4-12b",
                "http://localhost:1234/v1",
                CoordinateSpace::Pixels,
            ),
            (
                "vllm:Qwen/Qwen3-VL-32B-Instruct",
                "http://localhost:8000/v1",
                CoordinateSpace::Norm1000,
            ),
            (
                "openai-compatible:anything-at-all",
                "http://localhost:8000/v1",
                CoordinateSpace::Pixels,
            ),
        ] {
            let p = get_provider(spec, &cfg, &e).unwrap();
            assert_eq!(p.base_url(), url, "{spec}");
            assert_eq!(p.coordinate_space(), space, "{spec}");
            assert_eq!(p.format(), Some(WireFormat::OpenAiChat));
        }
    }

    #[test]
    fn errors_name_the_fix() {
        let cfg = Config::default();
        let e = env(&[]);
        let err = |s: &str| get_provider(s, &cfg, &e).err().unwrap().to_string();
        assert!(err("nope:x").contains("[providers.NAME]"));
        assert!(err("ollama").contains("needs a model"));
        assert!(err("gemini-live:").contains("needs a model"));
        // Realtime models plan too: Gemini Live points on the 0-1000 grid.
        let live = get_provider("gemini-live:models/gemini-4-live", &cfg, &e).unwrap();
        assert_eq!(live.name(), "gemini-live:gemini-4-live");
        assert_eq!(live.coordinate_space(), CoordinateSpace::Norm1000);
        let rt = get_provider("realtime:gpt-realtime-2.1", &cfg, &e).unwrap();
        assert_eq!(rt.name(), "openai-realtime:gpt-realtime-2.1");
        assert_eq!(rt.format(), None);
        // The ChatGPT plan needs no model and no key.
        assert_eq!(get_provider("chatgpt:", &cfg, &e).unwrap().name(), "chatgpt:default");
        assert_eq!(get_provider("codex:gpt-6", &cfg, &e).unwrap().name(), "chatgpt:gpt-6");
        let bad = env(&[("FREEFALL_OLLAMA_BASE_URL", "http://10.0.0.5:11434/v1")]);
        assert!(
            get_provider("ollama:x", &cfg, &bad)
                .err()
                .unwrap()
                .to_string()
                .contains("cleartext")
        );
    }

    #[test]
    fn coordinate_space_override() {
        let cfg = Config {
            coordinate_space: "norm1000".into(),
            ..Config::default()
        };
        let p = get_provider("ollama:llava", &cfg, &env(&[])).unwrap();
        assert_eq!(p.coordinate_space(), CoordinateSpace::Norm1000);
        assert_eq!(
            get_provider("gemini:models/gemini-3.1-flash", &Config::default(), &env(&[]))
                .unwrap()
                .name(),
            "gemini:gemini-3.1-flash"
        );
    }
}
