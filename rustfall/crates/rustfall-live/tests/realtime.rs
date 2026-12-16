//! The realtime providers: what they send and read matches the Python
//! backends (tests/fixtures/realtime.json from
//! scripts/gen_realtime_fixtures.py), and they work over a real WebSocket
//! (a local server stands in for the provider) and through proxies.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use hyper_util::client::proxy::matcher::Matcher;
use rustfall_brain::screen::ScreenFrame;
use rustfall_config::Config;
use rustfall_live::agent::tools;
use rustfall_live::base::{LiveBackend, LiveEvent, ToolSpec, Usage};
use rustfall_live::gemini::{self, GeminiLiveBackend, SessionConfig};
use rustfall_live::openai::{self, Flavor, ImageBook, RealtimeBackend};
use rustfall_live::ws::{self, Proxy};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

fn fixture() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/realtime.json");
    let text = std::fs::read_to_string(p).unwrap().replace("\r\n", "\n");
    serde_json::from_str(&text).unwrap()
}

fn usage_json(u: &Usage) -> Value {
    u.to_json()
}

/// A LiveEvent as the generator writes it (only the fields that are set).
fn event_json(e: &LiveEvent) -> Value {
    let mut m = Map::new();
    let mut put = |k: &str, v: Value| {
        m.insert(k.into(), v);
    };
    match e {
        LiveEvent::TranscriptIn { text, final_ } => {
            put("kind", json!("transcript_in"));
            if !text.is_empty() {
                put("text", json!(text));
            }
            if *final_ {
                put("final", json!(true));
            }
        }
        LiveEvent::TranscriptOut(t) => {
            put("kind", json!("transcript_out"));
            if !t.is_empty() {
                put("text", json!(t));
            }
        }
        LiveEvent::AudioOut(a) => {
            put("kind", json!("audio_out"));
            put("audio", json!(base64::engine::general_purpose::STANDARD.encode(a)));
        }
        LiveEvent::ToolCall { call_id, name, args } => {
            put("kind", json!("tool_call"));
            if !call_id.is_empty() {
                put("call_id", json!(call_id));
            }
            if !name.is_empty() {
                put("name", json!(name));
            }
            if !args.is_empty() {
                put("args", Value::Object(args.clone()));
            }
        }
        LiveEvent::ToolCancel(ids) => {
            put("kind", json!("tool_cancel"));
            put("args", json!({"ids": ids}));
        }
        LiveEvent::Interrupted => put("kind", json!("interrupted")),
        LiveEvent::Activity(on) => {
            put("kind", json!("activity"));
            if *on {
                put("active", json!(true));
            }
        }
        LiveEvent::TurnComplete => put("kind", json!("turn_complete")),
        LiveEvent::Usage(u) => {
            put("kind", json!("usage"));
            put("usage", usage_json(u));
        }
        LiveEvent::Error(t) => {
            put("kind", json!("error"));
            put("text", json!(t));
        }
        LiveEvent::Closed => put("kind", json!("closed")),
    }
    Value::Object(m)
}

fn tool_specs(names: &Value) -> Vec<ToolSpec> {
    let all = tools();
    names
        .as_array()
        .unwrap()
        .iter()
        .map(|n| all.iter().find(|t| t.name == n.as_str().unwrap()).unwrap().clone())
        .collect()
}

fn session_config(kw: &Value) -> SessionConfig {
    let mut c = SessionConfig::default();
    for (k, v) in kw.as_object().unwrap() {
        match k.as_str() {
            "input_audio_transcription" => c.input_audio_transcription = v.as_bool().unwrap(),
            "silence_duration_ms" => c.silence_duration_ms = v.as_u64(),
            "media_resolution" => c.media_resolution = v.as_str().map(str::to_string),
            "thinking_level" => c.thinking_level = v.as_str().map(str::to_string),
            "proactive_video" => c.proactive_video = v.as_bool().unwrap(),
            "disable_automatic_vad" => c.disable_automatic_vad = v.as_bool().unwrap(),
            "prefix_padding_ms" => c.prefix_padding_ms = v.as_u64(),
            "turn_coverage" => c.turn_coverage = v.as_str().map(str::to_string),
            "compression_trigger_tokens" => c.compression_trigger_tokens = v.as_u64(),
            "compression_target_tokens" => c.compression_target_tokens = v.as_u64(),
            "enable_context_compression" => c.enable_context_compression = v.as_bool().unwrap(),
            "enable_session_resumption" => c.enable_session_resumption = v.as_bool().unwrap(),
            other => panic!("unknown config key {other}"),
        }
    }
    c
}

#[test]
fn gemini_urls_setup_usage_and_events_match_python() {
    let f = fixture();
    let g = &f["gemini"];
    for (base, want) in g["ws_url"].as_object().unwrap() {
        assert_eq!(gemini::build_ws_url(base), want.as_str().unwrap(), "{base}");
    }
    for case in g["setup"].as_array().unwrap() {
        let got = gemini::build_setup_message(
            "gemini-4-live",
            &session_config(&case["config"]),
            case["system"].as_str().unwrap(),
            &tool_specs(&case["tools"]),
            case["max_tokens"].as_u64(),
            case["handle"].as_str(),
        );
        assert_eq!(got, case["setup"], "{}", case["name"]);
    }
    for case in g["usage"].as_array().unwrap() {
        assert_eq!(usage_json(&gemini::usage_from(&case["meta"])), case["usage"], "{case}");
    }
    for case in g["events"].as_array().unwrap() {
        let got: Vec<Value> = gemini::events_from(&case["message"]).iter().map(event_json).collect();
        assert_eq!(Value::Array(got), case["events"], "{}", case["message"]);
    }
}

#[test]
fn openai_and_qwen_messages_match_python() {
    let f = fixture();
    let o = &f["openai"];
    assert_eq!(
        openai::realtime_url(Flavor::OpenAi, "https://api.openai.com/v1/", "gpt-realtime-2.1"),
        o["url"].as_str().unwrap()
    );
    assert_eq!(
        openai::realtime_url(Flavor::Qwen, openai::QWEN_BASE_URL, openai::QWEN_MODEL),
        o["qwen_url"].as_str().unwrap()
    );
    let all = tools();
    let update = |fl, sys, t: &[ToolSpec], ms, speak, tr| openai::session_update(fl, sys, t, ms, speak, tr);
    assert_eq!(
        update(Flavor::OpenAi, "sys", &all, 300, false, Some("gpt-4o-mini-transcribe")),
        o["session_update"]
    );
    assert_eq!(
        update(Flavor::OpenAi, "sys", &[], 500, true, None),
        o["session_update_speak"]
    );
    assert_eq!(
        update(Flavor::Qwen, "sys", &all, 300, false, None),
        o["qwen_session_update"]
    );
    assert_eq!(
        update(Flavor::Qwen, "s", &[], 300, true, None),
        o["qwen_session_update_bare"]
    );
    for case in o["usage"].as_array().unwrap() {
        assert_eq!(
            usage_json(&openai::usage_from(&case["usage_in"])),
            case["usage"],
            "{case}"
        );
    }
    for case in o["events"].as_array().unwrap() {
        let got: Vec<Value> = openai::events_from(&case["event"]).iter().map(event_json).collect();
        assert_eq!(Value::Array(got), case["events"], "{}", case["event"]);
    }
    for run in o["images"].as_array().unwrap() {
        let mut book = ImageBook::default();
        book.keep = run["keep"].as_u64().unwrap() as usize;
        let mut sent = Vec::new();
        let mut messages = Vec::new();
        for (i, kind) in run["pattern"].as_str().unwrap().chars().enumerate() {
            let crop = kind == 'C';
            let frame = rustfall_llm::Frame {
                jpeg: Arc::new(vec![i as u8]),
                width: 16,
                height: 16,
            };
            let mut content = vec![json!({"type": "input_image", "image_url": frame.data_url()})];
            if crop {
                content.insert(0, json!({"type": "input_text", "text": "update"}));
            }
            match book.add(crop, content) {
                Some(m) => {
                    sent.push(true);
                    messages.extend(m);
                }
                None => sent.push(false),
            }
        }
        assert_eq!(json!(sent), run["sent"], "{}", run["pattern"]);
        assert_eq!(Value::Array(messages), run["messages"], "{}", run["pattern"]);
    }
}

// ----------------------------------------------------------------- a server

/// One accepted provider socket: the request path and headers, then frames.
struct Conn {
    path: String,
    headers: BTreeMap<String, String>,
    ws: WebSocketStream<TcpStream>,
}

impl Conn {
    async fn recv(&mut self) -> Value {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("client message in time")
                .expect("socket open")
                .expect("frame");
            if let Message::Text(t) = m {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }

    async fn send(&mut self, v: Value) {
        self.ws.send(Message::text(v.to_string())).await.unwrap();
    }
}

/// A provider on 127.0.0.1: every accepted socket comes out of the channel.
async fn server() -> (String, mpsc::UnboundedReceiver<Conn>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else { return };
            let tx = tx.clone();
            tokio::spawn(async move {
                let seen = Arc::new(std::sync::Mutex::new((String::new(), BTreeMap::new())));
                let s2 = seen.clone();
                let cb = move |req: &Request, resp: Response| {
                    let mut s = s2.lock().unwrap();
                    s.0 = req.uri().to_string();
                    for (k, v) in req.headers() {
                        s.1.insert(k.as_str().to_string(), v.to_str().unwrap_or("").to_string());
                    }
                    Ok(resp)
                };
                if let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, cb).await {
                    let (path, headers) = seen.lock().unwrap().clone();
                    let _ = tx.send(Conn { path, headers, ws });
                }
            });
        }
    });
    (format!("http://{addr}"), rx)
}

async fn accept(rx: &mut mpsc::UnboundedReceiver<Conn>) -> Conn {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("a connection in time")
        .unwrap()
}

async fn next_event(rx: &mut mpsc::UnboundedReceiver<LiveEvent>) -> LiveEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("an event in time")
        .expect("stream open")
}

fn frame(meta: Option<Value>) -> ScreenFrame {
    let mut f = ScreenFrame::new(
        rustfall_llm::Frame {
            jpeg: Arc::new(vec![0xff, 0xd8, 1, 2]),
            width: 32,
            height: 16,
        },
        0.0,
    );
    if let Some(Value::Object(m)) = meta {
        f.meta = m;
    }
    f
}

#[tokio::test]
async fn gemini_talks_setup_tools_and_resumes_after_go_away() {
    let (base, mut conns) = server().await;
    let b = GeminiLiveBackend::new(
        "gemini-4-live",
        Some("k-test".into()),
        &format!("{base}/v1beta"),
        SessionConfig::live(Some(300)),
    )
    .unwrap();
    let mut events = b.events().unwrap();
    let all = tools();
    let server_side = tokio::spawn(async move {
        let mut c = accept(&mut conns).await;
        assert!(
            c.path.contains("v1beta.GenerativeService.BidiGenerateContent"),
            "{}",
            c.path
        );
        assert_eq!(c.headers.get("x-goog-api-key").map(String::as_str), Some("k-test"));
        let setup = c.recv().await;
        assert_eq!(setup["setup"]["model"], "models/gemini-4-live");
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"],
            300
        );
        assert_eq!(setup["setup"]["sessionResumption"], json!({}));
        c.send(json!({"setupComplete": {}})).await;
        (c, conns)
    });
    b.connect("sys", &all).await.unwrap();
    let (mut c, mut conns) = server_side.await.unwrap();

    c.send(json!({"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}))
        .await;
    c.send(json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "act", "args": {"lines": ["press enter"]}}]}}))
        .await;
    match next_event(&mut events).await {
        LiveEvent::ToolCall { call_id, name, .. } => assert_eq!((call_id.as_str(), name.as_str()), ("c1", "act")),
        other => panic!("{other:?}"),
    }
    b.send_tool_result("c1", "act", &json!({"ok": true})).await.unwrap();
    let reply = c.recv().await;
    assert_eq!(
        reply,
        json!({"toolResponse": {"functionResponses": [{"id": "c1", "name": "act", "response": {"ok": true}}]}})
    );

    // Audio is resampled to 16 kHz; frames are capped at 1 fps.
    b.send_audio(&vec![0u8; 4800], 24_000).await.unwrap();
    let audio = c.recv().await;
    assert_eq!(audio["realtimeInput"]["audio"]["mimeType"], "audio/pcm;rate=16000");
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(audio["realtimeInput"]["audio"]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(pcm.len(), 3200);
    assert!(b.send_frame(&frame(None), "").await.unwrap());
    assert!(!b.send_frame(&frame(None), "").await.unwrap());
    let video = c.recv().await;
    assert_eq!(video["realtimeInput"]["video"]["mimeType"], "image/jpeg");
    assert_eq!((b.frames_sent(), b.frames_dropped()), (1, 1));

    // goAway: a new socket resumes with the handle, and events keep coming.
    c.send(json!({"goAway": {"timeLeft": "5s"}})).await;
    let mut c2 = accept(&mut conns).await;
    let setup = c2.recv().await;
    assert_eq!(setup["setup"]["sessionResumption"], json!({"handle": "h1"}));
    c2.send(json!({"setupComplete": {}})).await;
    c2.send(json!({"serverContent": {"outputTranscription": {"text": "again"}, "turnComplete": true}}))
        .await;
    assert_eq!(next_event(&mut events).await, LiveEvent::TranscriptOut("again".into()));
    assert_eq!(next_event(&mut events).await, LiveEvent::TurnComplete);
    assert_eq!(b.reconnects(), 1);
    b.send_text("hello").await.unwrap();
    assert_eq!(c2.recv().await, json!({"realtimeInput": {"text": "hello"}}));

    // The old socket is gone; closing the backend ends the new one.
    b.close().await;
    assert!(b.send_text("late").await.is_err());
    drop(c);
}

#[tokio::test]
async fn gemini_reports_a_drop_without_a_handle_and_setup_errors() {
    let (base, mut conns) = server().await;
    let b = GeminiLiveBackend::new("", Some("gk-session-test".into()), &base, SessionConfig::live(None)).unwrap();
    let mut events = b.events().unwrap();
    let server_side = tokio::spawn(async move {
        let mut c = accept(&mut conns).await;
        c.recv().await;
        c.send(json!({"setupComplete": {}})).await;
        c.ws.close(Some(CloseFrame {
            code: CloseCode::Policy,
            reason: "bad gk-session-test".into(),
        }))
        .await
        .unwrap();
        conns
    });
    b.connect("", &[]).await.unwrap();
    let mut conns = server_side.await.unwrap();
    let err = next_event(&mut events).await;
    assert_eq!(
        err,
        LiveEvent::Error("Gemini Live WebSocket closed (code=1008, reason=bad [redacted])".into())
    );
    assert_eq!(next_event(&mut events).await, LiveEvent::Closed);

    let b = GeminiLiveBackend::new("", Some("gk-session-test".into()), &base, SessionConfig::default()).unwrap();
    let server_side = tokio::spawn(async move {
        let mut c = accept(&mut conns).await;
        c.recv().await;
        c.send(json!({"error": {"status": "PERMISSION_DENIED"}})).await;
        c
    });
    let e = b.connect("", &[]).await.unwrap_err();
    assert_eq!(e, "Gemini Live setup error: PERMISSION_DENIED");
    drop(server_side.await);
}

#[tokio::test]
async fn openai_realtime_sends_crops_on_a_full_screen_and_forgets_them_on_reconnect() {
    let (base, mut conns) = server().await;
    let b = RealtimeBackend::new(
        Flavor::OpenAi,
        "",
        Some("sk-test".into()),
        &format!("{base}/v1/"),
        400,
        false,
    )
    .unwrap();
    assert_eq!(b.name(), "openai-realtime:gpt-realtime-2.1");
    let mut events = b.events().unwrap();
    let all = tools();
    b.connect("sys", &all).await.unwrap();
    let mut c = accept(&mut conns).await;
    assert_eq!(c.path, "/v1/realtime?model=gpt-realtime-2.1");
    assert_eq!(
        c.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test")
    );
    let update = c.recv().await;
    assert_eq!(update["type"], "session.update");
    assert_eq!(
        update["session"]["audio"]["input"]["turn_detection"]["silence_duration_ms"],
        400
    );
    assert!(!b.prefers_crops());

    let crop = || frame(Some(json!({"crop": [8, 8, 16, 16]})));
    assert!(!b.send_frame(&crop(), "update").await.unwrap());
    assert!(b.send_frame(&frame(None), "").await.unwrap());
    assert_eq!(c.recv().await["item"]["id"], "img_000001");
    assert!(b.prefers_crops());
    assert!(b.send_frame(&crop(), "update").await.unwrap());
    let item = c.recv().await;
    assert_eq!(
        item["item"]["content"][0],
        json!({"type": "input_text", "text": "update"})
    );
    assert!(!b.prefers_crops());
    assert!(!b.send_frame(&crop(), "update").await.unwrap());

    c.send(json!({"type": "response.function_call_arguments.done", "call_id": "c9", "name": "find", "arguments": "{\"target\": \"OK\"}"}))
        .await;
    match next_event(&mut events).await {
        LiveEvent::ToolCall { call_id, args, .. } => {
            assert_eq!(call_id, "c9");
            assert_eq!(args["target"], "OK");
        }
        other => panic!("{other:?}"),
    }
    b.send_tool_result("c9", "find", &json!({"found": "OK button", "é": 1}))
        .await
        .unwrap();
    let out = c.recv().await;
    assert_eq!(out["item"]["type"], "function_call_output");
    assert_eq!(out["item"]["output"], "{\"found\": \"OK button\", \"\\u00e9\": 1}");
    assert_eq!(c.recv().await, json!({"type": "response.create"}));

    // A new conversation: no crop before a full screen, no stale deletes.
    b.close().await;
    b.connect("sys", &all).await.unwrap();
    let mut c2 = accept(&mut conns).await;
    assert_eq!(c2.recv().await["type"], "session.update");
    assert!(!b.send_frame(&crop(), "update").await.unwrap());
    assert!(b.send_frame(&frame(None), "").await.unwrap());
    assert_eq!(c2.recv().await["type"], "conversation.item.create");
    c2.ws.close(None).await.unwrap();
    // The first socket's reader is gone, so only the second one's close shows.
    assert_eq!(next_event(&mut events).await, LiveEvent::Error("closed (1005)".into()));
    assert_eq!(next_event(&mut events).await, LiveEvent::Closed);
    drop(c);
}

#[tokio::test]
async fn qwen_sends_images_to_the_image_buffer_and_audio_at_16k() {
    let (base, mut conns) = server().await;
    let b = RealtimeBackend::new(Flavor::Qwen, "", Some("dk-test".into()), &base, 300, false).unwrap();
    assert_eq!(b.name(), "qwen-realtime:qwen3.8-omni-flash-realtime");
    assert!(!b.prefers_crops());
    b.connect("sys", &tools()).await.unwrap();
    let mut c = accept(&mut conns).await;
    assert_eq!(c.path, "/realtime?model=qwen3.8-omni-flash-realtime");
    assert_eq!(
        c.recv().await["session"]["input_audio_transcription"]["model"],
        "gummy-realtime-v1"
    );
    assert!(b.send_frame(&frame(None), "").await.unwrap());
    let img = c.recv().await;
    assert_eq!(img["type"], "input_image_buffer.append");
    assert_eq!(img["image"], "/9gBAg==");
    b.send_audio(&vec![0u8; 4800], 24_000).await.unwrap();
    let audio = c.recv().await;
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(audio["audio"].as_str().unwrap())
        .unwrap();
    assert_eq!(pcm.len(), 3200);
    b.close().await;
}

#[test]
fn make_backend_needs_each_vendors_key() {
    let cfg = Config::default();
    let none: BTreeMap<String, String> = BTreeMap::new();
    let err = |spec: &str| match rustfall_live::make_backend(spec, &cfg, &none, 300) {
        Err(e) => e,
        Ok(b) => panic!("{} built without a key", b.name()),
    };
    assert_eq!(
        err("gemini-live:gemini-4-live"),
        "no Gemini API key (set GEMINI_API_KEY)"
    );
    assert_eq!(
        err("openai-realtime:gpt-realtime-2.1"),
        "no openai API key (set OPENAI_API_KEY)"
    );
    assert_eq!(err("qwen:"), "no qwen API key (set DASHSCOPE_API_KEY)");
    assert!(err("nope:x").contains("unknown live provider 'nope'"));

    let env: BTreeMap<String, String> = [
        ("GOOGLE_API_KEY", "g-test"),
        ("OPENAI_API_KEY", "o-test"),
        ("DASHSCOPE_API_KEY", "d-test"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let name = |spec: &str| rustfall_live::make_backend(spec, &cfg, &env, 300).unwrap().name();
    assert_eq!(name(""), "gemini-live:gemini-4-live");
    assert_eq!(name("gemini:models/gemini-4-live"), "gemini-live:gemini-4-live");
    assert_eq!(
        name("realtime:gpt-realtime-2.1-mini"),
        "openai-realtime:gpt-realtime-2.1-mini"
    );
    assert_eq!(name("dashscope:"), "qwen-realtime:qwen3.8-omni-flash-realtime");
    assert_eq!(name("fake:fixture"), "fake:fixture");

    // A base URL that would send the key in the clear is refused.
    let mut bad = env.clone();
    bad.insert("FREEFALL_OPENAI_BASE_URL".into(), "http://example.com/v1".into());
    let e = rustfall_live::make_backend("openai:", &cfg, &bad, 300).err().unwrap();
    assert!(e.contains("cleartext"), "{e}");
}

// ------------------------------------------------------------------ proxies

#[test]
fn proxies_come_from_the_settings_but_never_for_loopback() {
    let m = Matcher::builder()
        .all("http://u:p@10.0.0.1:3128")
        .no("skip.example.com")
        .build();
    assert_eq!(
        ws::pick_proxy(&m, None, "", "live.example.com", 443).unwrap(),
        Some(Proxy::Http {
            host: "10.0.0.1".into(),
            port: 3128,
            auth: Some("Basic dTpw".into()),
        })
    );
    assert_eq!(ws::pick_proxy(&m, None, "", "skip.example.com", 443).unwrap(), None);
    for host in ["127.0.0.1", "localhost", "::1", "[::1]"] {
        assert_eq!(ws::pick_proxy(&m, None, "", host, 443).unwrap(), None, "{host}");
    }

    let none = Matcher::builder().build();
    assert_eq!(ws::pick_proxy(&none, None, "", "live.example.com", 443).unwrap(), None);
    assert_eq!(
        ws::pick_proxy(&none, Some("socks5h://a:b@10.0.0.2:1080"), "", "live.example.com", 443).unwrap(),
        Some(Proxy::Socks5 {
            host: "10.0.0.2".into(),
            port: 1080,
            auth: Some(("a".into(), "b".into())),
        })
    );
    assert_eq!(
        ws::pick_proxy(
            &none,
            Some("socks5://10.0.0.2:1080"),
            "example.com",
            "live.example.com",
            443
        )
        .unwrap(),
        None
    );
    let tls = Matcher::builder().all("https://10.0.0.3:443").build();
    let e = ws::pick_proxy(&tls, None, "", "live.example.com", 443).unwrap_err();
    assert_eq!(e, "Live cannot use a https:// proxy; set an http:// or socks5:// proxy");
}

/// A proxy on 127.0.0.1 that records what it is asked and answers `reply`.
async fn fake_proxy(reply: &'static [u8], read: usize) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut got = vec![0u8; read];
        let mut n = 0;
        while n < read {
            match s.read(&mut got[n..]).await {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
            if got[..n].ends_with(b"\r\n\r\n") {
                break;
            }
        }
        got.truncate(n);
        s.write_all(reply).await.unwrap();
        got
    });
    (port, task)
}

#[tokio::test]
async fn http_proxies_get_a_connect_for_the_provider_host() {
    let (port, asked) = fake_proxy(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n", 4096).await;
    let proxy = Proxy::Http {
        host: "127.0.0.1".into(),
        port,
        auth: Some("Basic dTpw".into()),
    };
    let e = ws::open_via("wss://live.invalid/ws", &[], Some(&proxy))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        "the proxy refused CONNECT: HTTP/1.1 407 Proxy Authentication Required"
    );
    let asked = String::from_utf8(asked.await.unwrap()).unwrap();
    assert!(asked.starts_with("CONNECT live.invalid:443 HTTP/1.1\r\n"), "{asked}");
    assert!(asked.contains("Proxy-Authorization: Basic dTpw\r\n"), "{asked}");
}

#[tokio::test]
async fn socks_proxies_resolve_the_provider_host() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut hello = [0u8; 3];
        s.read_exact(&mut hello).await.unwrap();
        s.write_all(&[5, 0]).await.unwrap();
        let mut req = vec![0u8; 5 + 12 + 2];
        s.read_exact(&mut req).await.unwrap();
        // Host unreachable.
        s.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        [hello.to_vec(), req].concat()
    });
    let proxy = Proxy::Socks5 {
        host: "127.0.0.1".into(),
        port,
        auth: None,
    };
    let e = ws::open_via("wss://live.invalid/ws", &[], Some(&proxy))
        .await
        .unwrap_err();
    assert_eq!(e, "the SOCKS proxy could not reach live.invalid:443 (code 4)");
    let mut want = vec![5, 1, 0, 5, 1, 0, 3, 12];
    want.extend_from_slice(b"live.invalid");
    want.extend_from_slice(&443u16.to_be_bytes());
    assert_eq!(asked.await.unwrap(), want);
}
