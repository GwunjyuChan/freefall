//! Anthropic Messages, streamed (providers/anthropic.py).

use serde_json::{Map, Value, json};

use super::{HttpProvider, Mapped, u64_at};
use crate::{ProviderError, Request, Role, StreamEvent};

pub const API_VERSION: &str = "2023-06-01";

pub fn build_payload(model: &str, req: &Request) -> Value {
    let system: Vec<&str> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.content.as_str())
        .collect();
    let mut convo: Vec<Value> = req
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .map(|m| json!({"role": m.role.as_str(), "content": [{"type": "text", "text": m.content}]}))
        .collect();
    if !req.images.is_empty() {
        if convo.last().is_none_or(|m| m["role"] != "user") {
            convo.push(json!({"role": "user", "content": []}));
        }
        let last = convo.last_mut().expect("a user message");
        let mut blocks: Vec<Value> = req
            .images
            .iter()
            .map(|f| json!({"type": "image", "source": {"type": "base64", "media_type": f.mime(), "data": f.b64()}}))
            .collect();
        blocks.extend(last["content"].as_array().cloned().unwrap_or_default());
        last["content"] = Value::Array(blocks);
    }
    let mut payload = json!({"model": model, "max_tokens": req.max_tokens, "messages": convo, "stream": true});
    if !system.is_empty() {
        payload["system"] = json!(system.join("\n\n"));
    }
    payload
}

pub fn request(p: &HttpProvider, req: &Request) -> (String, Vec<(String, String)>, Value) {
    let headers = vec![
        ("x-api-key".to_string(), p.key.clone().unwrap_or_default()),
        ("anthropic-version".to_string(), API_VERSION.to_string()),
        ("content-type".to_string(), "application/json".to_string()),
    ];
    (
        format!("{}/messages", p.base_url),
        headers,
        build_payload(&p.model, req),
    )
}

pub fn events(ev: Map<String, Value>) -> Result<Mapped, ProviderError> {
    let ev = Value::Object(ev);
    let bad = || ProviderError::Failed("Anthropic sent an invalid content block delta".into());
    match ev.get("type").and_then(Value::as_str).unwrap_or("") {
        "content_block_delta" => {
            let delta = ev.get("delta").and_then(Value::as_object).ok_or_else(bad)?;
            if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
                return Ok(Mapped::Events(vec![]));
            }
            let text = delta.get("text").and_then(Value::as_str).ok_or_else(bad)?;
            Ok(Mapped::Events(if text.is_empty() {
                vec![]
            } else {
                vec![StreamEvent::Text(text.into())]
            }))
        }
        "message_start" => Ok(Mapped::Events(vec![StreamEvent::Usage {
            input: u64_at(ev.pointer("/message/usage/input_tokens")),
            output: None,
        }])),
        "message_delta" => Ok(Mapped::Events(vec![StreamEvent::Usage {
            input: None,
            output: u64_at(ev.pointer("/usage/output_tokens")),
        }])),
        "error" => {
            let kind = ev.pointer("/error/type").and_then(Value::as_str).unwrap_or("unknown");
            Err(ProviderError::Failed(format!("Anthropic error: {kind}")))
        }
        "message_stop" => Ok(Mapped::End(vec![])),
        _ => Ok(Mapped::Events(vec![])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, Message};

    #[test]
    fn system_apart_images_first() {
        let r = Request {
            messages: vec![Message::system("a"), Message::system("b"), Message::user("t")],
            images: vec![Frame::solid(2, 2, [1, 2, 3])],
            max_tokens: 9,
        };
        let p = build_payload("claude", &r);
        assert_eq!(p["system"], "a\n\nb");
        let content = p["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["media_type"], "image/jpeg");
        assert_eq!(content[1], json!({"type": "text", "text": "t"}));
    }

    #[test]
    fn thinking_deltas_are_skipped() {
        let ev: Map<String, Value> =
            serde_json::from_str(r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"x"}}"#)
                .unwrap();
        assert!(matches!(events(ev).unwrap(), Mapped::Events(v) if v.is_empty()));
    }
}
