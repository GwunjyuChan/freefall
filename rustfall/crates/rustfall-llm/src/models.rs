//! What models a server actually has (`rustfall models`), instead of a fixed
//! list: `/v1/models` for OpenAI-style servers, Ollama's `/api/tags` and
//! `/api/show` (which says whether a model reads images), Anthropic's and
//! Gemini's model lists.

use rustfall_config::{Config, Env, WireFormat};
use serde_json::{Value, json};

use crate::ProviderError;
use crate::adapters::anthropic::API_VERSION;
use crate::http::{get_json, post_json};
use crate::registry::{is_ollama, resolve_vendor};

#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    /// Reads images, when the server says so.
    pub vision: Option<bool>,
}

/// Ollama's native API root: the base URL without a trailing `/v1`.
pub fn ollama_root(base_url: &str) -> String {
    base_url.trim_end_matches('/').trim_end_matches("/v1").to_string()
}

pub async fn list_models(vendor: &str, cfg: &Config, env: &dyn Env) -> Result<Vec<ModelInfo>, ProviderError> {
    let Some((format, base_vendor)) = resolve_vendor(vendor, cfg) else {
        return Err(ProviderError::Config(format!("unknown provider vendor {vendor:?}")));
    };
    let base = cfg
        .base_url(&base_vendor, env)
        .map_err(|e| ProviderError::Config(e.to_string()))?;
    let key_vendor = if cfg.key_envs.contains_key(&base_vendor) {
        base_vendor.clone()
    } else {
        "openai-compatible".into()
    };
    let key = cfg.api_key(&key_vendor, env);
    let secrets: Vec<String> = key.iter().cloned().collect();
    match format {
        WireFormat::OpenAiChat if is_ollama(vendor, &base) => ollama_models(&ollama_root(&base), &secrets).await,
        WireFormat::OpenAiChat | WireFormat::OpenAiResponses => {
            let headers: Vec<(String, String)> = key
                .iter()
                .map(|k| ("authorization".to_string(), format!("Bearer {k}")))
                .collect();
            let v = get_json(&format!("{base}/models"), &headers, &secrets).await?;
            Ok(ids(&v, "data", "id", ""))
        }
        WireFormat::Anthropic => {
            let headers = vec![
                ("x-api-key".to_string(), key.clone().unwrap_or_default()),
                ("anthropic-version".to_string(), API_VERSION.to_string()),
            ];
            let v = get_json(&format!("{base}/models?limit=100"), &headers, &secrets).await?;
            Ok(ids(&v, "data", "id", ""))
        }
        WireFormat::Gemini => {
            let headers = vec![("x-goog-api-key".to_string(), key.clone().unwrap_or_default())];
            let v = get_json(&format!("{base}/models?pageSize=1000"), &headers, &secrets).await?;
            let models = v.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
            Ok(models
                .iter()
                .filter(|m| {
                    m.get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().any(|x| x == "generateContent"))
                })
                .filter_map(|m| m.get("name").and_then(Value::as_str))
                .map(|n| ModelInfo {
                    id: n.trim_start_matches("models/").to_string(),
                    vision: None,
                })
                .collect())
        }
    }
}

fn ids(v: &Value, list: &str, field: &str, strip: &str) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = v
        .get(list)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get(field).and_then(Value::as_str))
        .map(|id| ModelInfo {
            id: id.trim_start_matches(strip).to_string(),
            vision: None,
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

async fn ollama_models(root: &str, secrets: &[String]) -> Result<Vec<ModelInfo>, ProviderError> {
    let tags = get_json(&format!("{root}/api/tags"), &[], secrets).await?;
    let mut out = ids(&tags, "models", "name", "");
    for m in &mut out {
        // Ollama 0.6+ lists capabilities ("completion", "vision", "tools").
        if let Ok(show) = post_json(&format!("{root}/api/show"), &[], &json!({"model": m.id}), secrets).await {
            m.vision = show
                .get("capabilities")
                .and_then(Value::as_array)
                .map(|caps| caps.iter().any(|c| c == "vision"));
        }
    }
    Ok(out)
}
