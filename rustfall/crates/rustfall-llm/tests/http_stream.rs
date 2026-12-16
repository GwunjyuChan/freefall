//! The adapters against a scripted local HTTP server: what they send, and how
//! they read what comes back.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use rustfall_config::Config;
use rustfall_llm::{Frame, Message, Request, StreamEvent, get_provider};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One canned reply per request, in order. Returns the base URL and the
/// recorded requests (path, headers, JSON body).
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

async fn server(replies: Vec<(u16, &'static str, String)>) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let seen2 = seen.clone();
    tokio::spawn(async move {
        for (status, ctype, body) in replies {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let (head, body_in) = loop {
                let n = sock.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..i]).to_string();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    while buf.len() < i + 4 + len {
                        let n = sock.read(&mut tmp).await.unwrap();
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    break (head, buf[i + 4..i + 4 + len].to_vec());
                }
            };
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            let json = serde_json::from_slice(&body_in).unwrap_or(Value::Null);
            seen2.lock().unwrap().push((path, head.to_ascii_lowercase(), json));
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
        }
    });
    (format!("http://127.0.0.1:{}", addr.port()), seen)
}

fn req() -> Request {
    Request {
        messages: vec![Message::system("sys"), Message::user("open settings")],
        images: vec![Frame::solid(8, 8, [0, 0, 255])],
        max_tokens: 100,
    }
}

async fn collect(
    spec: &str,
    cfg: &Config,
    env: &BTreeMap<String, String>,
) -> (String, Vec<StreamEvent>, Option<String>) {
    let p = get_provider(spec, cfg, env).unwrap();
    let mut s = p.stream(req());
    let (mut text, mut evs, mut err) = (String::new(), Vec::new(), None);
    while let Some(ev) = s.next().await {
        match ev {
            Ok(StreamEvent::Text(t)) => text.push_str(&t),
            Ok(ev) => evs.push(ev),
            Err(e) => {
                err = Some(e.to_string());
                break;
            }
        }
    }
    (text, evs, err)
}

fn sse(events: &[&str]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

#[tokio::test]
async fn ollama_streams_text_with_thinking_off() {
    let body = sse(&[
        r#"{"choices":[{"delta":{"content":"click 10 "}}]}"#,
        r#"{"choices":[{"delta":{"content":"20\ndone \"ok\"\n"}}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":7}}"#,
        "[DONE]",
    ]);
    let (base, seen) = server(vec![(200, "text/event-stream", body)]).await;
    let env: BTreeMap<String, String> = [("FREEFALL_OLLAMA_BASE_URL".to_string(), format!("{base}/v1"))].into();
    let (text, evs, err) = collect("ollama:qwen2.5vl:7b", &Config::default(), &env).await;
    assert_eq!(err, None);
    assert_eq!(text, "click 10 20\ndone \"ok\"\n");
    assert!(evs.contains(&StreamEvent::Usage {
        input: Some(50),
        output: Some(7)
    }));
    let (path, head, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(path, "/v1/chat/completions");
    assert!(!head.contains("authorization"), "a local server gets no key");
    assert_eq!(body["model"], "qwen2.5vl:7b");
    assert_eq!(body["think"], false);
    assert_eq!(body["reasoning_effort"], "none");
    assert_eq!(body["messages"][1]["content"][0]["type"], "image_url");
}

#[tokio::test]
async fn custom_provider_from_config_with_key() {
    let body = sse(&[r#"{"choices":[{"delta":{"content":"wait 100\n"}}]}"#]);
    let (base, seen) = server(vec![(200, "text/event-stream", body)]).await;
    let dir = std::env::temp_dir().join(format!("rustfall-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!("reasoning_effort = \"low\"\n[providers.lab]\nbase_url = \"{base}/v1\"\napi_key_env = \"LAB_KEY\"\n"),
    )
    .unwrap();
    let env: BTreeMap<String, String> = [("LAB_KEY".to_string(), "lab-secret-123".to_string())].into();
    let (cfg, _) = rustfall_config::load_config(Some(&path), None, &env).unwrap();
    let (text, _, err) = collect("lab:my-finetune-v3", &cfg, &env).await;
    assert_eq!((text.as_str(), err), ("wait 100\n", None));
    let (_, head, body) = seen.lock().unwrap()[0].clone();
    assert!(head.contains("authorization: bearer lab-secret-123"));
    assert_eq!(body["model"], "my-finetune-v3");
    assert_eq!(body["reasoning_effort"], "low");
    assert!(body.get("think").is_none());
}

#[tokio::test]
async fn http_errors_are_short_and_keyless() {
    let (base, _) = server(vec![(
        401,
        "application/json",
        r#"{"error":{"message":"bad key lab-secret-123"}}"#.into(),
    )])
    .await;
    let env: BTreeMap<String, String> = [
        ("FREEFALL_OPENAI_COMPATIBLE_BASE_URL".to_string(), base.clone()),
        ("OPENAI_COMPATIBLE_API_KEY".to_string(), "lab-secret-123".to_string()),
    ]
    .into();
    let (_, _, err) = collect("openai-compatible:m", &Config::default(), &env).await;
    let err = err.unwrap();
    assert!(err.starts_with("HTTP 401 from 127.0.0.1"), "{err}");
    assert!(!err.contains("lab-secret-123"), "{err}");
}

#[tokio::test]
async fn gemini_retries_without_thinking_after_400() {
    let ok = sse(&[
        r#"{"candidates":[{"content":{"parts":[{"text":"press cmd+l\n"}]}}],"usageMetadata":{"promptTokenCount":3}}"#,
    ]);
    let (base, seen) = server(vec![
        (
            400,
            "application/json",
            r#"{"error":{"status":"INVALID_ARGUMENT","message":"thinking"}}"#.into(),
        ),
        (200, "text/event-stream", ok),
    ])
    .await;
    let env: BTreeMap<String, String> = [
        ("FREEFALL_GEMINI_BASE_URL".to_string(), base),
        ("GEMINI_API_KEY".to_string(), "g".to_string()),
    ]
    .into();
    let (text, _, err) = collect("gemini:gemini-3.1-flash-lite", &Config::default(), &env).await;
    assert_eq!((text.as_str(), err), ("press cmd+l\n", None));
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0, "/models/gemini-3.1-flash-lite:streamGenerateContent?alt=sse");
    assert_eq!(
        seen[0].2["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "minimal"
    );
    assert!(seen[1].2["generationConfig"].get("thinkingConfig").is_none());
    assert_eq!(
        seen[1].2["contents"][0]["parts"][0]["inline_data"]["mime_type"],
        "image/jpeg"
    );
}

#[tokio::test]
async fn anthropic_needs_message_stop() {
    let cut = sse(&[r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"click"}}"#]);
    let full = sse(&[
        r#"{"type":"message_start","message":{"usage":{"input_tokens":9}}}"#,
        r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"done \"x\"\n"}}"#,
        r#"{"type":"message_stop"}"#,
    ]);
    let (base, seen) = server(vec![(200, "text/event-stream", cut), (200, "text/event-stream", full)]).await;
    let env: BTreeMap<String, String> = [
        ("FREEFALL_ANTHROPIC_BASE_URL".to_string(), base),
        ("ANTHROPIC_API_KEY".to_string(), "a".to_string()),
    ]
    .into();
    let (_, _, err) = collect("anthropic:claude-x", &Config::default(), &env).await;
    assert!(err.unwrap().contains("ended before"));
    let (text, evs, err) = collect("anthropic:claude-x", &Config::default(), &env).await;
    assert_eq!((text.as_str(), err), ("done \"x\"\n", None));
    assert!(evs.contains(&StreamEvent::Usage {
        input: Some(9),
        output: None
    }));
    assert!(seen.lock().unwrap()[1].1.contains("anthropic-version: 2023-06-01"));
}

#[tokio::test]
async fn hosted_vendors_without_a_key_fail_before_sending() {
    let env = BTreeMap::new();
    for spec in [
        "openrouter:x/y",
        "anthropic:c",
        "gemini:g",
        "openai:o",
        "deepseek:deepseek-flash",
    ] {
        let (_, _, err) = collect(spec, &Config::default(), &env).await;
        assert!(err.unwrap().starts_with("no "), "{spec}");
    }
}

#[tokio::test]
async fn ollama_model_list_with_vision() {
    let tags = r#"{"models":[{"name":"qwen2.5vl:7b"},{"name":"llama3.2:3b"}]}"#.to_string();
    let (base, _) = server(vec![
        (200, "application/json", tags),
        // Asked in name order: llama3.2 first, then qwen2.5vl.
        (
            200,
            "application/json",
            r#"{"capabilities":["completion","tools"]}"#.into(),
        ),
        (
            200,
            "application/json",
            r#"{"capabilities":["completion","vision"]}"#.into(),
        ),
    ])
    .await;
    let env: BTreeMap<String, String> = [("FREEFALL_OLLAMA_BASE_URL".to_string(), format!("{base}/v1"))].into();
    let models = rustfall_llm::models::list_models("ollama", &Config::default(), &env)
        .await
        .unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!((models[0].id.as_str(), models[0].vision), ("llama3.2:3b", Some(false)));
    assert_eq!((models[1].id.as_str(), models[1].vision), ("qwen2.5vl:7b", Some(true)));
}
