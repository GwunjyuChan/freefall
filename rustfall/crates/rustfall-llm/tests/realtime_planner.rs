//! Realtime models as the planner against the Python providers
//! (fixtures/realtime_planner.json, from scripts/gen_realtime_planner_fixtures.py):
//! a loopback WebSocket server replays each scripted connection, and the
//! client must send the same messages and turn the replies into the same
//! text or the same error.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustfall_llm::adapters::gemini_live::GeminiLiveProvider;
use rustfall_llm::adapters::openai_realtime::OpenAiRealtimeProvider;
use rustfall_llm::{Frame, Message, Provider, Request, Role, StreamEvent};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{Request as HsRequest, Response as HsResponse};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

fn fixtures() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/realtime_planner.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// What the server saw on one connection.
#[derive(Debug, Default)]
struct Seen {
    path: String,
    headers: BTreeMap<String, String>,
    sent: Vec<Value>,
}

/// Serve the scripted connections in order; each one's record comes out of
/// the channel when the connection ends.
async fn serve(script: Vec<Value>) -> (u16, mpsc::UnboundedReceiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for conn in script {
            let Ok((tcp, _)) = listener.accept().await else { return };
            let head = Arc::new(std::sync::Mutex::new(Seen::default()));
            let h2 = head.clone();
            let cb = move |req: &HsRequest, resp: HsResponse| {
                let mut s = h2.lock().unwrap();
                s.path = req.uri().to_string();
                for (k, v) in req.headers() {
                    s.headers
                        .insert(k.as_str().to_string(), v.to_str().unwrap_or("").to_string());
                }
                Ok(resp)
            };
            let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(tcp, cb).await else {
                return;
            };
            let mut seen = std::mem::take(&mut *head.lock().unwrap());
            let msgs = conn["messages"].as_array().unwrap().clone();
            let mut next = 0;
            let mut closed = false;
            loop {
                // Hand out every message the client has sent enough for.
                while next < msgs.len() && msgs[next]["after"].as_u64().unwrap() as usize <= seen.sent.len() {
                    let text = msgs[next]["message"].to_string();
                    if ws.send(WsMessage::text(text)).await.is_err() {
                        break;
                    }
                    next += 1;
                }
                if next == msgs.len()
                    && !closed
                    && let Some(close) = conn["close"].as_object()
                    && close["after"].as_u64().unwrap() as usize <= seen.sent.len()
                {
                    let frame = CloseFrame {
                        code: CloseCode::from(close["code"].as_u64().unwrap() as u16),
                        reason: close["reason"].as_str().unwrap().to_string().into(),
                    };
                    let _ = ws.send(WsMessage::Close(Some(frame))).await;
                    closed = true;
                }
                match ws.next().await {
                    Some(Ok(WsMessage::Text(t))) => seen.sent.push(serde_json::from_str(&t).unwrap()),
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
            let _ = tx.send(seen);
        }
    });
    (port, rx)
}

fn request(case: &Value) -> Request {
    let messages = case["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            let content = m["content"].as_str().unwrap();
            match m["role"].as_str().unwrap() {
                "system" => Message::system(content),
                "assistant" => Message::assistant(content),
                _ => Message::user(content),
            }
        })
        .collect();
    let images = case["images"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| Frame {
            jpeg: Arc::new(
                f["jpeg"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|b| b.as_u64().unwrap() as u8)
                    .collect(),
            ),
            width: f["width"].as_u64().unwrap() as u32,
            height: f["height"].as_u64().unwrap() as u32,
        })
        .collect();
    Request {
        messages,
        images,
        max_tokens: case["max_tokens"].as_u64().unwrap() as u32,
    }
}

/// Text chunks (Python may yield an empty one; Rustfall never does) and the error.
async fn run(p: &dyn Provider, req: Request) -> (Vec<String>, Option<String>) {
    let mut s = p.stream(req);
    let mut out = Vec::new();
    let next = async {
        while let Some(item) = s.next().await {
            match item {
                Ok(StreamEvent::Text(t)) => out.push(t),
                Ok(_) => {}
                Err(e) => return Some(e.to_string()),
            }
        }
        None
    };
    let err = tokio::time::timeout(Duration::from_secs(10), next)
        .await
        .expect("the turn ends in time");
    (out, err)
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

async fn check_connections(
    name: &str,
    key: &str,
    header: &str,
    want: &[Value],
    rx: &mut mpsc::UnboundedReceiver<Seen>,
) {
    for (i, conn) in want.iter().enumerate() {
        let seen = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("{name}: connection {i} ends"))
            .unwrap();
        let url = conn["url"].as_str().unwrap();
        let path = &url[url.find("://").unwrap() + 3..];
        let path = &path[path.find('/').unwrap()..];
        assert_eq!(seen.path, path, "{name}: path of connection {i}");
        let want_header = conn["headers"].as_object().unwrap().values().next().unwrap();
        assert_eq!(
            seen.headers.get(header),
            want_header.as_str().map(String::from).as_ref(),
            "{name}"
        );
        assert!(want_header.as_str().unwrap().contains(key));
        assert_eq!(
            seen.sent,
            conn["sent"].as_array().unwrap().clone(),
            "{name}: sent on connection {i}"
        );
    }
}

#[tokio::test]
async fn openai_realtime_plans_like_python() {
    let f = fixtures();
    let key = f["key"].as_str().unwrap();
    for case in f["openai"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let conns = case["connections"].as_array().unwrap();
        // The URL as Python builds it, then the same client on loopback.
        let p = OpenAiRealtimeProvider::new("gpt-realtime-2.1", Some(key.into()), case["base_url"].as_str().unwrap());
        assert_eq!(p.url(), conns[0]["url"].as_str().unwrap(), "{name}");
        let (port, mut rx) = serve(conns.clone()).await;
        let p = OpenAiRealtimeProvider::new(
            "gpt-realtime-2.1",
            Some(key.into()),
            &format!("ws://127.0.0.1:{port}/v1"),
        );
        let (out, err) = run(&p, request(case)).await;
        assert_eq!(out, texts(&case["out"]), "{name}");
        assert_eq!(err.as_deref(), case["error"].as_str(), "{name}");
        check_connections(name, key, "authorization", conns, &mut rx).await;
    }
}

#[tokio::test]
async fn gemini_live_plans_like_python() {
    let f = fixtures();
    let key = f["key"].as_str().unwrap();
    for case in f["gemini"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let turns = case["turns"].as_array().unwrap();
        let script: Vec<Value> = turns
            .iter()
            .flat_map(|t| t["connections"].as_array().unwrap().clone())
            .collect();
        let (port, mut rx) = serve(script).await;
        // One provider for every turn: the resumption handle carries over.
        let p = GeminiLiveProvider::new(
            "models/gemini-4-live",
            Some(key.into()),
            &format!("http://127.0.0.1:{port}/v1beta"),
        );
        assert_eq!(p.name(), "gemini-live:gemini-4-live");
        for (i, turn) in turns.iter().enumerate() {
            let (out, err) = run(&p, request(turn)).await;
            assert_eq!(out, texts(&turn["out"]), "{name} turn {i}");
            assert_eq!(err.as_deref(), turn["error"].as_str(), "{name} turn {i}");
            check_connections(
                name,
                key,
                "x-goog-api-key",
                turn["connections"].as_array().unwrap(),
                &mut rx,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn missing_keys_say_which_one() {
    let req = Request {
        messages: vec![Message {
            role: Role::User,
            content: "hi".into(),
        }],
        images: vec![],
        max_tokens: 10,
    };
    let (_, err) = run(&OpenAiRealtimeProvider::new("m", None, ""), req.clone()).await;
    assert_eq!(err.unwrap(), "no OpenAI API key (set OPENAI_API_KEY)");
    let (_, err) = run(&GeminiLiveProvider::new("", Some(String::new()), ""), req).await;
    assert_eq!(err.unwrap(), "no Gemini API key (set GEMINI_API_KEY)");
}
