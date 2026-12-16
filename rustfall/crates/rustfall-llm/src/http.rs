//! Shared HTTP helpers (providers/_http.py): one pooled client per base URL,
//! SSE POST, JSON GET/POST, and error text that never carries a key.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use async_stream::try_stream;
use futures_util::{Stream, StreamExt};
use serde_json::{Map, Value};

use crate::ProviderError;
use crate::sse::SseParser;

pub const USER_AGENT: &str = concat!("rustfall/", env!("CARGO_PKG_VERSION"));

/// One client per origin. A local model must not need NO_PROXY to be
/// reachable, and must never send its frames through a proxy: loopback hosts
/// get a client with proxies off.
pub fn client_for(base_url: &str) -> reqwest::Client {
    static CLIENTS: OnceLock<Mutex<HashMap<String, reqwest::Client>>> = OnceLock::new();
    let origin = origin(base_url);
    let mut map = CLIENTS.get_or_init(Default::default).lock().expect("client pool lock");
    map.entry(origin.clone())
        .or_insert_with(|| {
            let mut b = reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(60));
            if is_loopback_url(&origin) {
                b = b.no_proxy();
            }
            b.build().expect("HTTP client builds")
        })
        .clone()
}

fn origin(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => u.origin().ascii_serialization(),
        Err(_) => url.to_string(),
    }
}

pub fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn is_loopback_url(url: &str) -> bool {
    rustfall_config::is_loopback(&host_of(url))
}

/// Scrub known key values and common key shapes from text that may be shown
/// or logged (redact.py, simplified: the key values themselves plus prefixes
/// of well-known key formats).
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for s in secrets.iter().filter(|s| s.len() >= 8) {
        out = out.replace(s.as_str(), "[redacted]");
    }
    const PREFIXES: &[&str] = &["sk-", "sk_", "AIza", "gsk_", "xai-", "pk-", "rk-"];
    let mut result = String::with_capacity(out.len());
    let mut token = String::new();
    let flush = |token: &mut String, result: &mut String| {
        let looks_secret = token.len() >= 20 && PREFIXES.iter().any(|p| token.starts_with(p));
        result.push_str(if looks_secret { "[redacted]" } else { token });
        token.clear();
    };
    for ch in out.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            token.push(ch);
        } else {
            flush(&mut token, &mut result);
            result.push(ch);
        }
    }
    flush(&mut token, &mut result);
    result
}

/// The error message from an error body, with credentials scrubbed; drops
/// account ids and other echoed fields; keeps the error code.
pub fn safe_error_text(body: &[u8], secrets: &[String]) -> String {
    let raw = String::from_utf8_lossy(body).into_owned();
    let mut text = raw.clone();
    if let Ok(data) = serde_json::from_str::<Value>(&raw) {
        let mut err = match &data {
            Value::Object(m) => m.get("error").cloned().unwrap_or(data.clone()),
            other => other.clone(),
        };
        if let Value::Array(a) = &err
            && let Some(Value::Object(first)) = a.first()
        {
            err = first.get("error").cloned().unwrap_or(Value::Object(first.clone()));
        }
        text = match &err {
            Value::Object(m) => {
                let msg = ["message", "type", "status"]
                    .iter()
                    .find_map(|k| {
                        m.get(*k)
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| err.to_string());
                let code = m.get("code").or_else(|| m.get("status")).and_then(|c| match c {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                });
                match code {
                    Some(c) if !msg.contains(&c) => format!("{c}: {msg}"),
                    _ => msg,
                }
            }
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
    }
    redact(&text, secrets).chars().take(400).collect()
}

pub enum SseItem {
    Headers,
    Json(Map<String, Value>),
}

/// POST `payload` and yield each SSE `data:` JSON object as it arrives.
pub fn sse_post(
    url: String,
    headers: Vec<(String, String)>,
    payload: Value,
    secrets: Vec<String>,
) -> impl Stream<Item = Result<SseItem, ProviderError>> + Send {
    try_stream! {
        let client = client_for(&url);
        let mut req = client.post(&url).json(&payload);
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let host = host_of(&url);
        let resp = req.send().await.map_err(|e| transport_error(&host, e, &secrets))?;
        yield SseItem::Headers;
        let status = resp.status();
        if status.as_u16() >= 400 {
            let body = resp.bytes().await.unwrap_or_default();
            Err(ProviderError::Failed(format!("HTTP {} from {host}: {}", status.as_u16(), safe_error_text(&body, &secrets))))?;
            return;
        }
        let mut parser = SseParser::new();
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| transport_error(&host, e, &secrets))?;
            for obj in parser.feed(&chunk) {
                yield SseItem::Json(obj);
            }
            if parser.done() {
                break;
            }
        }
        for obj in parser.finish() {
            yield SseItem::Json(obj);
        }
    }
}

fn transport_error(host: &str, e: reqwest::Error, secrets: &[String]) -> ProviderError {
    let what = if e.is_connect() {
        "cannot connect (is the server running?)".to_string()
    } else if e.is_timeout() {
        "timed out".to_string()
    } else {
        // reqwest errors can carry the URL; keys never travel in URLs here,
        // but scrub anyway.
        redact(&e.to_string(), secrets)
    };
    ProviderError::Failed(format!("{host}: {what}"))
}

pub async fn get_json(url: &str, headers: &[(String, String)], secrets: &[String]) -> Result<Value, ProviderError> {
    let mut req = client_for(url).get(url).timeout(Duration::from_secs(15));
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    finish_json(url, req, secrets).await
}

pub async fn post_json(
    url: &str,
    headers: &[(String, String)],
    payload: &Value,
    secrets: &[String],
) -> Result<Value, ProviderError> {
    let mut req = client_for(url).post(url).json(payload).timeout(Duration::from_secs(15));
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    finish_json(url, req, secrets).await
}

async fn finish_json(url: &str, req: reqwest::RequestBuilder, secrets: &[String]) -> Result<Value, ProviderError> {
    let host = host_of(url);
    let resp = req.send().await.map_err(|e| transport_error(&host, e, secrets))?;
    let status = resp.status().as_u16();
    let body = resp.bytes().await.map_err(|e| transport_error(&host, e, secrets))?;
    if status >= 400 {
        return Err(ProviderError::Failed(format!(
            "HTTP {status} from {host}: {}",
            safe_error_text(&body, secrets)
        )));
    }
    serde_json::from_slice(&body).map_err(|_| ProviderError::Failed(format!("{host} did not answer with JSON")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_keys_and_shapes() {
        let s = redact(
            "bad key abcd1234efgh and sk-proj-AAAAAAAAAAAAAAAAAAAAAA.",
            &["abcd1234efgh".into()],
        );
        assert_eq!(s, "bad key [redacted] and [redacted].");
    }

    #[test]
    fn error_text_keeps_message_and_code() {
        let body = br#"{"error":{"message":"model not found","code":"model_not_found","account":"acct_1"}}"#;
        assert_eq!(safe_error_text(body, &[]), "model_not_found: model not found");
        let body = br#"[{"error":{"code":400,"message":"API key not valid","status":"INVALID_ARGUMENT"}}]"#;
        assert_eq!(safe_error_text(body, &[]), "400: API key not valid");
        assert_eq!(safe_error_text(b"plain text", &[]), "plain text");
    }
}
