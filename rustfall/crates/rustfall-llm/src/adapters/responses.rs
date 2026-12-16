//! OpenAI Responses, streamed (providers/openai_responses.py).

use serde_json::{Map, Value, json};

use super::{HttpProvider, Mapped, u64_at};
use crate::{ProviderError, Request, StreamEvent};

pub fn build_payload(model: &str, req: &Request) -> Value {
    let mut items: Vec<Value> = req
        .messages
        .iter()
        .map(|m| json!({"role": m.role.as_str(), "content": m.content}))
        .collect();
    if !req.images.is_empty() {
        if items.last().is_none_or(|m| m["role"] != "user") {
            items.push(json!({"role": "user", "content": ""}));
        }
        let last = items.last_mut().expect("a user message");
        let text = last["content"].as_str().unwrap_or("").to_string();
        let mut parts = Vec::new();
        if !text.is_empty() {
            parts.push(json!({"type": "input_text", "text": text}));
        }
        parts.extend(
            req.images
                .iter()
                .map(|f| json!({"type": "input_image", "image_url": f.data_url()})),
        );
        last["content"] = Value::Array(parts);
    }
    json!({"model": model, "input": items, "stream": true, "store": false, "max_output_tokens": req.max_tokens})
}

pub fn request(p: &HttpProvider, req: &Request) -> (String, Vec<(String, String)>, Value) {
    let key = p.key.clone().unwrap_or_default();
    let headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("authorization".to_string(), format!("Bearer {key}")),
    ];
    (
        format!("{}/responses", p.base_url),
        headers,
        build_payload(&p.model, req),
    )
}

pub fn events(ev: Map<String, Value>) -> Result<Mapped, ProviderError> {
    let ev = Value::Object(ev);
    let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "response.output_text.delta" => {
            let text = ev.get("delta").and_then(Value::as_str).unwrap_or("");
            Ok(Mapped::Events(if text.is_empty() {
                vec![]
            } else {
                vec![StreamEvent::Text(text.into())]
            }))
        }
        "response.completed" => {
            let usage = ev.pointer("/response/usage");
            Ok(Mapped::End(vec![StreamEvent::Usage {
                input: u64_at(usage.and_then(|u| u.get("input_tokens"))),
                output: u64_at(usage.and_then(|u| u.get("output_tokens"))),
            }]))
        }
        "error" | "response.failed" | "response.incomplete" | "response.refusal.done" => {
            Err(ProviderError::Failed(format!("OpenAI Responses: {kind}")))
        }
        _ => Ok(Mapped::Events(vec![])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, Message};

    #[test]
    fn text_then_images() {
        let r = Request {
            messages: vec![Message::system("s"), Message::user("t")],
            images: vec![Frame::solid(2, 2, [1, 2, 3])],
            max_tokens: 9,
        };
        let p = build_payload("gpt", &r);
        let parts = p["input"][1]["content"].as_array().unwrap();
        assert_eq!(parts[0], json!({"type": "input_text", "text": "t"}));
        assert_eq!(parts[1]["type"], "input_image");
        assert_eq!(p["store"], false);
        assert_eq!(p["max_output_tokens"], 9);
    }
}
