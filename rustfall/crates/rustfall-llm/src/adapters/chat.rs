//! OpenAI Chat Completions, streamed (providers/openai_compatible.py,
//! openrouter.py, deepseek.py): Ollama, LM Studio, vLLM, llama.cpp server,
//! SGLang, OpenRouter, DeepSeek, Vercel and any compatible server.

use serde_json::{Map, Value, json};

use super::{HttpProvider, Mapped, u64_at};
use crate::{ProviderError, Request, StreamEvent};

pub fn build_payload(model: &str, req: &Request) -> Value {
    let mut out: Vec<Value> = req
        .messages
        .iter()
        .map(|m| json!({"role": m.role.as_str(), "content": m.content}))
        .collect();
    if !req.images.is_empty() {
        if out.last().is_none_or(|m| m["role"] != "user") {
            out.push(json!({"role": "user", "content": ""}));
        }
        let last = out.last_mut().expect("a user message");
        let text = last["content"].as_str().unwrap_or("").to_string();
        let mut parts: Vec<Value> = req
            .images
            .iter()
            .map(|f| json!({"type": "image_url", "image_url": {"url": f.data_url()}}))
            .collect();
        if !text.is_empty() {
            parts.push(json!({"type": "text", "text": text}));
        }
        last["content"] = Value::Array(parts);
    }
    json!({
        "model": model,
        "messages": out,
        "stream": true,
        "max_tokens": req.max_tokens,
        "temperature": 0.2,
        "stream_options": {"include_usage": true},
    })
}

pub fn payload(p: &HttpProvider, req: &Request) -> Value {
    let mut body = build_payload(&p.model, req);
    let obj = body.as_object_mut().expect("payload is an object");
    let q = &p.quirks;
    if q.openrouter {
        obj.insert("reasoning".into(), json!({"enabled": false}));
        obj.insert("usage".into(), json!({"include": true}));
    } else if q.deepseek {
        obj.insert("thinking".into(), json!({"type": "disabled"}));
    } else if q.think_off {
        // /v1/chat/completions reads reasoning_effort ("none" turns thinking
        // off); the native /api/chat reads think. Ollama ignores fields it
        // does not know, so both are sent.
        obj.insert("reasoning_effort".into(), json!("none"));
        obj.insert("think".into(), json!(false));
    } else if !q.reasoning_effort.trim().is_empty() {
        obj.insert("reasoning_effort".into(), json!(q.reasoning_effort.trim()));
    }
    body
}

pub fn headers(p: &HttpProvider) -> Vec<(String, String)> {
    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
    if let Some(k) = p.key.as_deref().filter(|k| !k.is_empty()) {
        h.push(("authorization".into(), format!("Bearer {k}")));
    }
    if p.quirks.openrouter {
        h.push(("x-title".into(), "Freefall".into()));
    }
    h
}

pub fn request(p: &HttpProvider, req: &Request) -> (String, Vec<(String, String)>, Value) {
    (format!("{}/chat/completions", p.base_url), headers(p), payload(p, req))
}

pub fn events(vendor: &str, ev: Map<String, Value>) -> Result<Mapped, ProviderError> {
    if let Some(err) = ev.get("error") {
        let msg = match err {
            Value::Object(m) => m.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
            other => other.to_string(),
        };
        let msg: String = msg.chars().take(200).collect();
        return Err(ProviderError::Failed(format!("{vendor} error: {msg}")));
    }
    let mut out = Vec::new();
    for choice in ev.get("choices").and_then(Value::as_array).into_iter().flatten() {
        if let Some(text) = choice.pointer("/delta/content").and_then(Value::as_str)
            && !text.is_empty()
        {
            out.push(StreamEvent::Text(text.to_string()));
        }
    }
    if let Some(usage) = ev.get("usage").filter(|u| u.is_object()) {
        out.push(StreamEvent::Usage {
            input: u64_at(usage.get("prompt_tokens")),
            output: u64_at(usage.get("completion_tokens")),
        });
    }
    Ok(Mapped::Events(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, Message};

    fn req(images: usize) -> Request {
        Request {
            messages: vec![Message::system("sys"), Message::user("task")],
            images: (0..images).map(|_| Frame::solid(4, 4, [0, 0, 0])).collect(),
            max_tokens: 600,
        }
    }

    #[test]
    fn images_go_before_the_text_of_the_last_user_message() {
        let p = build_payload("m", &req(1));
        let parts = p["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "image_url");
        assert!(
            parts[0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/jpeg;base64,")
        );
        assert_eq!(parts[1], json!({"type": "text", "text": "task"}));
        assert_eq!(p["stream_options"], json!({"include_usage": true}));
        assert_eq!(p["temperature"], json!(0.2));
    }

    #[test]
    fn text_only_stays_a_string() {
        let p = build_payload("m", &req(0));
        assert_eq!(p["messages"][1]["content"], "task");
    }

    #[test]
    fn deltas_errors_and_usage() {
        let ev = serde_json::from_str::<Map<String, Value>>(
            r#"{"choices":[{"delta":{"content":"click 1 2\n"}}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#,
        )
        .unwrap();
        let Mapped::Events(evs) = events("ollama", ev).unwrap() else {
            panic!()
        };
        assert_eq!(evs[0], StreamEvent::Text("click 1 2\n".into()));
        assert_eq!(
            evs[1],
            StreamEvent::Usage {
                input: Some(5),
                output: Some(3)
            }
        );
        let ev = serde_json::from_str::<Map<String, Value>>(r#"{"error":{"message":"model 'x' not found"}}"#).unwrap();
        assert_eq!(
            events("ollama", ev).err().unwrap().to_string(),
            "ollama error: model 'x' not found"
        );
    }
}
