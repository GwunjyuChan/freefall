//! Gemini Computer Use against the Python brain's answers
//! (fixtures/computer_use.json, written by scripts/gen_computer_use_fixtures.py):
//! every action on a Mac and on Windows, the request body, and whole
//! streamed replies served over loopback SSE.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use futures_util::StreamExt;
use rustfall_config::Config;
use rustfall_llm::adapters::computer_use::{self, ComputerUseProvider};
use rustfall_llm::keys::KeyHost;
use rustfall_llm::{Frame, Message, Provider, Request, Role, StreamEvent, get_provider};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn fixtures() -> Value {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/computer_use.json"))
        .unwrap()
        .replace("\r\n", "\n");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn actions_become_the_same_lines() {
    let f = fixtures();
    let cases = f["actions"].as_array().unwrap();
    assert!(cases.len() > 300);
    for c in cases {
        let got = computer_use::action_to_lines(
            c["name"].as_str().unwrap(),
            &c["args"],
            c["width"].as_u64().unwrap() as u32,
            c["height"].as_u64().unwrap() as u32,
            c["confirm"].as_bool().unwrap(),
            KeyHost {
                windows: c["windows"].as_bool().unwrap(),
            },
        );
        assert_eq!(json!(got), c["lines"], "{c}");
    }
}

fn message(v: &Value) -> Message {
    let content = v["content"].as_str().unwrap();
    match v["role"].as_str().unwrap() {
        "system" => Message::system(content),
        "assistant" => Message::assistant(content),
        _ => Message::user(content),
    }
}

fn frame(v: &Value) -> Frame {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(v["b64"].as_str().unwrap())
        .unwrap();
    assert_eq!(v["mime"], "image/jpeg");
    Frame {
        jpeg: Arc::new(bytes),
        width: v["width"].as_u64().unwrap() as u32,
        height: v["height"].as_u64().unwrap() as u32,
    }
}

#[test]
fn request_bodies_match() {
    for c in fixtures()["payloads"].as_array().unwrap() {
        let req = Request {
            messages: c["messages"].as_array().unwrap().iter().map(message).collect(),
            images: c["images"].as_array().unwrap().iter().map(frame).collect(),
            max_tokens: 321,
        };
        let got = computer_use::build_payload(&req, computer_use::DEFAULT_ENVIRONMENT, c["thinking_level"].as_str());
        assert_eq!(got, c["payload"], "{c}");
        assert!(
            req.messages
                .iter()
                .all(|m| m.role != Role::Assistant || got.to_string().contains("model"))
        );
    }
}

/// Serves one SSE reply with `events` and returns the base URL.
async fn sse_server(events: Vec<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 65536];
        // Headers, then the JSON body by content-length.
        loop {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            if let Some(i) = text.find("\r\n\r\n") {
                let len = text[..i]
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if buf.len() >= i + 4 + len {
                    break;
                }
            }
        }
        let head = String::from_utf8_lossy(&buf).to_string();
        assert!(
            head.starts_with("POST /models/gemini-4-neon:streamGenerateContent?alt=sse "),
            "{head}"
        );
        assert!(head.to_lowercase().contains("x-goog-api-key: k-test"), "{head}");
        let body: String = events.iter().map(|e| format!("data: {e}\r\n\r\n")).collect();
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(reply.as_bytes()).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn streamed_replies_become_the_same_lines() {
    let f = fixtures();
    let (w, h) = (
        f["frame"]["width"].as_u64().unwrap() as u32,
        f["frame"]["height"].as_u64().unwrap() as u32,
    );
    for c in f["streams"].as_array().unwrap() {
        let base = sse_server(c["events"].as_array().unwrap().clone()).await;
        let mut p = ComputerUseProvider::new("gemini-4-neon", Some("k-test".into()), &base);
        p.host = KeyHost { windows: false };
        let images = if c["with_image"].as_bool().unwrap() {
            vec![Frame::solid(w, h, [0, 0, 0])]
        } else {
            vec![]
        };
        let mut s = p.stream(Request {
            messages: vec![Message::user("go")],
            images,
            max_tokens: 800,
        });
        let (mut chunks, mut error) = (Vec::new(), Value::Null);
        while let Some(ev) = s.next().await {
            match ev {
                Ok(StreamEvent::Text(t)) => chunks.push(t),
                Ok(_) => {}
                Err(e) => {
                    error = json!(e.to_string());
                    break;
                }
            }
        }
        assert_eq!(json!(chunks), c["chunks"], "{}", c["name"]);
        assert_eq!(error, c["error"], "{}", c["name"]);
    }
}

#[tokio::test]
async fn a_rejected_thinking_level_is_dropped_once() {
    // First answer: HTTP 400; the retry has no thinkingConfig.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        for status in [400, 200] {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let body = loop {
                let n = sock.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = text.find("\r\n\r\n")
                    && let Ok(v) = serde_json::from_str::<Value>(&text[i + 4..])
                {
                    break v;
                }
            };
            seen2.lock().unwrap().push(body);
            let payload = if status == 400 {
                r#"{"error": {"code": 400, "message": "thinking level not supported"}}"#.to_string()
            } else {
                format!(
                    "data: {}\r\n\r\n",
                    json!({"candidates": [{"content": {"parts": [{"functionCall": {"name": "wait_5_seconds", "args": {}}}]}}]})
                )
            };
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            sock.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let p = ComputerUseProvider::new("gemini-3.5-flash-lite", Some("k".into()), &format!("http://{addr}"));
    assert_eq!(p.thinking_level.as_deref(), Some("minimal"));
    let mut s = p.stream(Request {
        messages: vec![Message::user("go")],
        images: vec![],
        max_tokens: 10,
    });
    let mut text = String::new();
    while let Some(ev) = s.next().await {
        if let StreamEvent::Text(t) = ev.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "wait 5000\n");
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "minimal"
    );
    assert!(seen[1]["generationConfig"].get("thinkingConfig").is_none());
}

#[tokio::test]
async fn the_registry_builds_it_with_the_gemini_key() {
    let cfg = Config::default();
    let env: BTreeMap<String, String> = [("GEMINI_API_KEY".to_string(), "k-x".to_string())].into();
    let p = get_provider("gemini-computer-use:", &cfg, &env).unwrap();
    assert_eq!(
        p.name(),
        format!("gemini-computer-use:{}", fixtures()["default_model"].as_str().unwrap())
    );
    assert_eq!(p.base_url(), computer_use::DEFAULT_BASE_URL);
    let p = get_provider("gemini-computer-use:models/gemini-3.5-flash-lite", &cfg, &env).unwrap();
    assert_eq!(p.name(), "gemini-computer-use:gemini-3.5-flash-lite");
    // No key: a plain error, nothing sent.
    let p = get_provider("gemini-computer-use:x", &cfg, &BTreeMap::new()).unwrap();
    let err = p
        .stream(Request {
            messages: vec![],
            images: vec![],
            max_tokens: 1,
        })
        .next()
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.to_string(), "no Gemini API key (set GEMINI_API_KEY)");
}
