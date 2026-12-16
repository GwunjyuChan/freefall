//! Google Gemini `streamGenerateContent`, SSE (providers/gemini.py).

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use super::{HttpProvider, Mapped, map_events, plain, u64_at};
use crate::http::sse_post;
use crate::{EventStream, ProviderError, Request, Role, StreamEvent};

/// Lowest-latency thinking setting for a control loop. Gemini 2.x Flash takes
/// `thinkingBudget: 0`; Gemini 3.x Flash (except 3.8) `thinkingLevel:
/// minimal`; Gemini 4 and 3.8 Flash `low`. Pro models keep their defaults.
pub fn default_thinking(model: &str) -> Option<Value> {
    let (major, minor) = version(model);
    if major >= 4 {
        if ["live", "image", "tts", "embedding", "decision"]
            .iter()
            .any(|t| model.contains(t))
        {
            return None;
        }
        return Some(json!({"thinkingLevel": "low"}));
    }
    if !model.contains("flash") {
        return None;
    }
    if major < 3 {
        return Some(json!({"thinkingBudget": 0}));
    }
    if major == 3 && minor >= 8 {
        return Some(json!({"thinkingLevel": "low"}));
    }
    Some(json!({"thinkingLevel": "minimal"}))
}

/// `gemini-3.1-flash` -> (3, 1); no version -> (2, 0).
fn version(model: &str) -> (u32, u32) {
    let Some(i) = model.find("gemini-") else { return (2, 0) };
    let rest = &model[i + 7..];
    let major: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let Ok(major) = major.parse() else { return (2, 0) };
    let after = &rest[rest.chars().take_while(char::is_ascii_digit).count()..];
    let minor = after
        .strip_prefix('.')
        .map(|m| m.chars().take_while(char::is_ascii_digit).collect::<String>())
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    (major, minor)
}

pub fn build_payload(req: &Request, thinking: Option<&Value>) -> Value {
    let system: Vec<&str> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.content.as_str())
        .collect();
    let mut contents: Vec<Value> = req
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .map(|m| {
            let role = if m.role == Role::Assistant { "model" } else { "user" };
            json!({"role": role, "parts": [{"text": m.content}]})
        })
        .collect();
    if !req.images.is_empty() {
        if contents.last().is_none_or(|m| m["role"] != "user") {
            contents.push(json!({"role": "user", "parts": []}));
        }
        let last = contents.last_mut().expect("a user message");
        let mut parts: Vec<Value> = req
            .images
            .iter()
            .map(|f| json!({"inline_data": {"mime_type": f.mime(), "data": f.b64()}}))
            .collect();
        parts.extend(last["parts"].as_array().cloned().unwrap_or_default());
        last["parts"] = Value::Array(parts);
    }
    let mut gen_cfg = json!({"maxOutputTokens": req.max_tokens, "temperature": 0.2});
    if let Some(t) = thinking {
        gen_cfg["thinkingConfig"] = t.clone();
    }
    let mut payload = json!({"contents": contents, "generationConfig": gen_cfg});
    if !system.is_empty() {
        payload["systemInstruction"] = json!({"parts": [{"text": system.join("\n\n")}]});
    }
    payload
}

pub fn events(ev: Map<String, Value>) -> Result<Mapped, ProviderError> {
    if let Some(err) = ev.get("error") {
        let status = err.get("status").and_then(Value::as_str).unwrap_or("unknown");
        return Err(ProviderError::Failed(format!("Gemini error: {status}")));
    }
    let mut out = Vec::new();
    for cand in ev.get("candidates").and_then(Value::as_array).into_iter().flatten() {
        for part in cand
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let thought = part.get("thought").and_then(Value::as_bool).unwrap_or(false);
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && !text.is_empty()
                && !thought
            {
                out.push(StreamEvent::Text(text.into()));
            }
        }
    }
    if let Some(u) = ev.get("usageMetadata") {
        out.push(StreamEvent::Usage {
            input: u64_at(u.get("promptTokenCount")),
            output: u64_at(u.get("candidatesTokenCount")),
        });
    }
    Ok(Mapped::Events(out))
}

/// Stream, retrying once without thinking config when the model rejects it
/// with HTTP 400 before any text.
pub fn stream(p: &HttpProvider, req: Request, secrets: Vec<String>) -> EventStream {
    let url = format!("{}/models/{}:streamGenerateContent?alt=sse", p.base_url, p.model);
    let headers = vec![
        ("x-goog-api-key".to_string(), p.key.clone().unwrap_or_default()),
        ("content-type".to_string(), "application/json".to_string()),
    ];
    let mut thinking = p.gemini_thinking.clone();
    Box::pin(async_stream::try_stream! {
        loop {
            let payload = build_payload(&req, thinking.as_ref());
            let mut s = std::pin::pin!(plain(map_events(sse_post(url.clone(), headers.clone(), payload, secrets.clone()), events)));
            let mut yielded = false;
            let mut retry = false;
            while let Some(ev) = s.next().await {
                match ev {
                    Ok(ev) => {
                        yielded |= matches!(ev, StreamEvent::Text(_));
                        yield ev;
                    }
                    Err(e) if thinking.is_some() && !yielded && e.to_string().contains("HTTP 400") => {
                        retry = true;
                        break;
                    }
                    Err(e) => Err(e)?,
                }
            }
            if retry {
                thinking = None;
                continue;
            }
            return;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_defaults() {
        assert_eq!(default_thinking("gemini-2.5-flash"), Some(json!({"thinkingBudget": 0})));
        assert_eq!(
            default_thinking("gemini-3.1-flash-lite"),
            Some(json!({"thinkingLevel": "minimal"}))
        );
        assert_eq!(
            default_thinking("gemini-3.8-flash"),
            Some(json!({"thinkingLevel": "low"}))
        );
        assert_eq!(default_thinking("gemini-4-pro"), Some(json!({"thinkingLevel": "low"})));
        assert_eq!(default_thinking("gemini-4-live"), None);
        assert_eq!(default_thinking("gemini-3-pro"), None);
        assert_eq!(default_thinking("custom"), None);
    }

    #[test]
    fn thought_parts_are_hidden() {
        let ev: Map<String, Value> = serde_json::from_str(
            r#"{"candidates":[{"content":{"parts":[{"text":"hmm","thought":true},{"text":"click 1 2\n"}]}}]}"#,
        )
        .unwrap();
        let Mapped::Events(v) = events(ev).unwrap() else {
            panic!()
        };
        assert_eq!(v, vec![StreamEvent::Text("click 1 2\n".into())]);
    }
}
