//! Live mode in a session over loopback WebSocket frames, as tests/test_live.py
//! runs it on the Python brain: the scripted live backend (fake:fixture), the
//! client answering ax.query and acknowledging lines, no network (a
//! realtime provider is a local WebSocket server).

use std::collections::BTreeMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustfall_brain::screen::FrameSource;
use rustfall_config::Config;
use rustfall_live::LiveEvent;
use rustfall_live::fake::FakeLiveBackend;
use rustfall_server::protocol::{MediaHeader, pack_media, parse_media};
use rustfall_server::{Hub, ServerConfig, Session};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

type Ws = WebSocketStream<TcpStream>;

fn fixture() -> Value {
    json!([
        {"role": "AXStaticText", "value": "Fixture", "x": 907, "y": 526, "w": 54, "h": 20},
        {"role": "AXTextField", "placeholder": "Search", "id": "search-field", "x": 907, "y": 558, "w": 259, "h": 20},
        {"role": "AXButton", "label": "Search", "id": "search-button", "x": 1172, "y": 558, "w": 57, "h": 20},
        {"role": "AXStaticText", "id": "result-label", "value": "Results for Jev", "x": 907, "y": 590, "w": 120, "h": 15},
        {"role": "AXButton", "title": "Jev result 1", "id": "result-1", "x": 907, "y": 612, "w": 90, "h": 16},
        {"role": "AXButton", "title": "Jev result 2", "id": "result-2", "x": 907, "y": 632, "w": 90, "h": 16},
        {"role": "AXButton", "title": "Jev result 3", "id": "result-3", "x": 907, "y": 652, "w": 90, "h": 16},
    ])
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([0, 0, 0]));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Jpeg)
        .unwrap();
    buf.into_inner()
}

fn tone(seconds: f64) -> Vec<u8> {
    let n = (seconds * 24000.0) as usize;
    (0..n)
        .flat_map(|i| {
            let v = (0.3 * 32767.0 * (2.0 * std::f64::consts::PI * 220.0 * i as f64 / 24000.0).sin()) as i16;
            v.to_le_bytes()
        })
        .collect()
}

fn silence(seconds: f64) -> Vec<u8> {
    vec![0; (seconds * 24000.0) as usize * 2]
}

fn config(stt: &str) -> Config {
    Config {
        provider: "fake".into(),
        decider: "fake".into(),
        stt: stt.into(),
        live_provider: "fake:fixture".into(),
        grounder: String::new(),
        ..Config::default()
    }
}

async fn send(ws: &mut Ws, kind: &str, data: Value) {
    ws.send(Message::text(json!({"type": kind, "data": data}).to_string()))
        .await
        .unwrap();
}

/// What the client saw: JSON events and binary media kinds.
#[derive(Default)]
struct Seen {
    events: Vec<Value>,
    media: Vec<u8>,
    lines: Vec<String>,
    ax_queries: usize,
}

struct Client {
    ws: Ws,
    s: Arc<Session>,
    _hub: Arc<Hub>,
    seen: Seen,
}

impl Client {
    async fn new(cfg: Config, create: Value) -> Client {
        Client::with_env(cfg, create, BTreeMap::new()).await
    }

    async fn with_env(cfg: Config, create: Value, env: BTreeMap<String, String>) -> Client {
        let scfg = Arc::new(ServerConfig {
            cfg,
            env: Box::new(env),
            provider: None,
            pointer: None,
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let hub = Hub::new(scfg);
        tokio::spawn(hub.clone().serve(listener));
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut ws = tokio_tungstenite::client_async(format!("ws://{addr}/v1/session"), stream)
            .await
            .unwrap()
            .0;
        let mut data = json!({"mode": "dry-run", "modes": ["dry-run", "background"], "capabilities": ["ax.query"]});
        data.as_object_mut()
            .unwrap()
            .extend(create.as_object().unwrap().clone());
        send(&mut ws, "session.create", data).await;
        let mut c = Client {
            ws,
            s: loop {
                if let Some(s) = hub.sessions().pop() {
                    break s;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            },
            _hub: hub,
            seen: Seen::default(),
        };
        c.until("session.created", |_| true).await;
        let frame = pack_media(
            MediaHeader {
                kind: 1,
                ts: 0.5,
                seq: 1,
            },
            &jpeg(1280, 831),
        );
        c.ws.send(Message::binary(frame)).await.unwrap();
        while c.s.ring.seq() != Some(1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        c
    }

    /// Answer the brain like a client (ax.query, commands) until `done`.
    async fn until(&mut self, kind: &str, done: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let msg = self.ws.next().await.expect("open").expect("a frame");
                let t = match msg {
                    Message::Text(t) => t,
                    Message::Binary(b) => {
                        self.seen.media.push(parse_media(&b).unwrap().0.kind);
                        continue;
                    }
                    _ => continue,
                };
                let ev: Value = serde_json::from_str(t.as_str()).unwrap();
                let d = ev["data"].clone();
                match ev["type"].as_str().unwrap() {
                    "ax.query" => {
                        self.seen.ax_queries += 1;
                        let reply = json!({"query_id": d["query_id"], "elements": fixture()});
                        send(&mut self.ws, "ax.result", reply).await;
                    }
                    "computer.commands" => {
                        for c in d["cmds"].as_array().unwrap() {
                            self.seen.lines.push(c["line"].as_str().unwrap_or("").to_string());
                            let r = json!({"results": [{"cmd_id": c["cmd_id"], "at": 1, "ok": true}]});
                            send(&mut self.ws, "computer.command.results", r).await;
                        }
                    }
                    _ => {}
                }
                self.seen.events.push(ev.clone());
                if ev["type"] == kind && done(&d) {
                    return d;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {kind}"))
    }

    async fn audio(&mut self, pcm: &[u8]) {
        for (i, chunk) in pcm.chunks(1920).enumerate() {
            let h = MediaHeader {
                kind: 2,
                ts: 1.0,
                seq: i as u32 + 1,
            };
            self.ws.send(Message::binary(pack_media(h, chunk))).await.unwrap();
        }
    }

    fn fake(&self) -> Arc<rustfall_live::LiveAgent> {
        self.s.live().expect("live is on")
    }
}

fn backend(agent: &rustfall_live::LiveAgent) -> &FakeLiveBackend {
    agent.backend.as_any().downcast_ref::<FakeLiveBackend>().unwrap()
}

#[tokio::test]
async fn the_scripted_live_model_searches_and_opens_the_second_result() {
    let mut c = Client::new(config("fake:search"), json!({})).await;
    send(&mut c.ws, "live.start", json!({})).await;
    let on = c.until("live.state", |_| true).await;
    assert_eq!(
        on,
        json!({"on": true, "provider": "fake:fixture", "fps": 1.0, "audio_rate": 24000})
    );
    // utterance 1, pause, utterance 2, pause: sent like a client mic
    for pcm in [tone(0.6), silence(0.5), tone(0.6), silence(0.5)] {
        c.audio(&pcm).await;
    }
    let agent = c.fake();
    let results = backend(&agent).results.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if results.lock().unwrap().len() >= 3 {
                break;
            }
            // Keep answering the brain while the tools run.
            let _ = tokio::time::timeout(Duration::from_millis(50), c.until("never", |_| false)).await;
        }
    })
    .await
    .expect("three tool results");
    let results = results.lock().unwrap().clone();
    let acts: Vec<&Value> = results.iter().filter(|(n, _)| n == "act").map(|(_, r)| r).collect();
    assert_eq!(acts.len(), 2, "{results:?}");
    assert!(acts.iter().all(|a| a["ok"] == true), "{results:?}");
    assert!(
        acts[0]["done"][0].as_str().unwrap().starts_with("click 1036 568"),
        "{acts:?}"
    );
    assert!(
        acts[1]["done"][0].as_str().unwrap().starts_with("click 952 640"),
        "{acts:?}"
    );
    assert_eq!(
        c.seen.lines[..4],
        ["click 1036 568", "type \"Jev\"", "press enter", "click 952 640"]
    );
    assert!(c.seen.ax_queries >= 2);
    assert!(agent.trace().iter().any(|t| t["vad"] == "end"));
    let users: Vec<&Value> = c
        .seen
        .events
        .iter()
        .filter(|e| e["type"] == "live.transcript" && e["data"]["role"] == "user")
        .collect();
    assert_eq!(
        users[0]["data"],
        json!({"role": "user", "text": "(utterance 1)", "final": true})
    );
    assert!(
        c.seen
            .events
            .iter()
            .any(|e| e["type"] == "live.activity" && e["data"]["active"] == true)
    );
}

#[tokio::test]
async fn live_audio_is_not_push_to_talk_and_esc_twice_ends_live() {
    let mut c = Client::new(config("fake:search"), json!({})).await;
    send(&mut c.ws, "live.start", json!({})).await;
    c.until("live.state", |d| d["on"] == true).await;
    c.audio(&tone(0.04)).await;
    let agent = c.fake();
    tokio::time::timeout(Duration::from_secs(2), async {
        while agent.metrics().audio_s <= 0.0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("live heard the audio");
    send(
        &mut c.ws,
        "computer.input.nack",
        json!({"scope": "escape", "cmd_ids": [], "released": []}),
    )
    .await;
    let off = c.until("live.state", |d| d["on"] == false).await;
    assert_eq!(off, json!({"on": false, "provider": "fake:fixture"}));
    assert!(c.s.live().is_none());
    // Nothing was buffered for push to talk.
    send(&mut c.ws, "input.audio.end", json!({})).await;
    c.until("error", |d| d["code"] == "audio_empty").await;
}

#[tokio::test]
async fn the_model_voice_reaches_the_client_only_when_it_asked() {
    for (data, voiced) in [
        (json!({}), false),
        (json!({"speak": "yes"}), false),
        (json!({"speak": true}), true),
    ] {
        let mut c = Client::new(config("fake:search"), json!({})).await;
        send(&mut c.ws, "live.start", data).await;
        c.until("live.state", |d| d["on"] == true).await;
        let agent = c.fake();
        backend(&agent).inject(LiveEvent::AudioOut(vec![1, 2, 1, 2]));
        backend(&agent).inject(LiveEvent::TranscriptOut("Done.".into()));
        c.until("live.transcript", |d| d["role"] == "agent").await;
        assert_eq!(c.seen.media, if voiced { vec![3] } else { vec![] });
        send(&mut c.ws, "live.stop", json!({})).await;
        c.until("live.state", |d| d["on"] == false).await;
    }
}

#[tokio::test]
async fn a_provider_disconnect_turns_live_off_and_it_can_start_again() {
    let mut c = Client::new(config("fake:search"), json!({})).await;
    send(&mut c.ws, "live.start", json!({})).await;
    c.until("live.state", |d| d["on"] == true).await;
    let old = c.fake();
    backend(&old).inject(LiveEvent::Closed);
    let off = c.until("live.state", |d| d["on"] == false).await;
    assert_eq!(off["error"], "live session closed");
    assert!(c.s.live().is_none() && old.is_closed());
    send(&mut c.ws, "live.stop", json!({})).await; // a late stop does not notify twice
    send(&mut c.ws, "live.start", json!({})).await;
    c.until("live.state", |d| d["on"] == true).await;
    assert!(c.s.live().is_some_and(|a| a.id != old.id));
    let states = c.seen.events.iter().filter(|e| e["type"] == "live.state").count();
    assert_eq!(states, 3);
}

#[tokio::test]
async fn live_says_why_it_did_not_start_and_the_session_goes_on() {
    // Voice stays on this Mac: the microphone never streams to a cloud model.
    let mut c = Client::new(config("whisper-local:base"), json!({})).await;
    send(
        &mut c.ws,
        "live.start",
        json!({"provider": "gemini-live:gemini-4-live"}),
    )
    .await;
    let off = c.until("live.state", |_| true).await;
    assert_eq!(off["on"], false);
    assert!(
        off["error"]
            .as_str()
            .unwrap()
            .starts_with("Voice stays on this Mac is on")
    );
    // A realtime provider without its key, then an unknown one.
    let mut c = Client::new(config("fake:search"), json!({"ui_language": "zh-Hans"})).await;
    send(
        &mut c.ws,
        "live.start",
        json!({"provider": "openai-realtime:gpt-realtime-2.1"}),
    )
    .await;
    let off = c.until("live.state", |_| true).await;
    assert_eq!(off["provider"], "openai-realtime:gpt-realtime-2.1");
    assert!(
        off["error"].as_str().unwrap() == "没有 openai 的 API key（请设置 OPENAI_API_KEY）",
        "{off}"
    );
    send(&mut c.ws, "live.start", json!({"provider": "nope:x"})).await;
    let off = c.until("live.state", |_| true).await;
    assert!(
        off["error"].as_str().unwrap().contains("unknown live provider 'nope'"),
        "{off}"
    );
    assert!(c.s.live().is_none());
    send(&mut c.ws, "live.start", json!({})).await;
    c.until("live.state", |d| d["on"] == true).await;
}

#[tokio::test]
async fn a_scripted_live_model_acts_only_in_dry_run_or_a_declared_app() {
    let mut c = Client::new(config("fake:search"), json!({"mode": "background"})).await;
    send(&mut c.ws, "live.start", json!({})).await;
    c.until("live.state", |d| d["on"] == true).await;
    let out = c.s.live_act(vec!["press enter".into()]).await;
    assert!(out[0].starts_with("denied: The Demo model is scripted"), "{out:?}");
}

#[tokio::test]
async fn a_live_act_holds_the_acting_turn() {
    let mut c = Client::new(config("fake:search"), json!({})).await;
    send(&mut c.ws, "live.start", json!({})).await;
    c.until("live.state", |d| d["on"] == true).await;
    let s = c.s.clone();
    let first = tokio::spawn(async move { s.live_act(vec!["press escape".into()]).await });
    // The line is in flight (the client has not acknowledged it yet).
    let cmd = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Some(Ok(Message::Text(t))) = c.ws.next().await else {
                continue;
            };
            let ev: Value = serde_json::from_str(t.as_str()).unwrap();
            if ev["type"] == "computer.commands" {
                return ev["data"]["cmds"][0].clone();
            }
        }
    })
    .await
    .unwrap();
    let second = c.s.live_act(vec!["press tab".into()]).await;
    assert!(second[0].starts_with("busy"), "{second:?}");
    assert!(c.s.start("scroll down", None, true).is_err());
    let r = json!({"results": [{"cmd_id": cmd["cmd_id"], "at": 1, "ok": true}]});
    send(&mut c.ws, "computer.command.results", r).await;
    let done = first.await.unwrap();
    assert!(
        done[0].starts_with("press escape") && done[0].contains("(ok"),
        "{done:?}"
    );
    assert!(!c.s.busy());
}

#[tokio::test]
async fn live_runs_on_a_realtime_provider_and_ends_when_it_hangs_up() {
    // A Gemini Live server on 127.0.0.1: setup, one `find` call, hang up.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut got: Vec<Value> = Vec::new();
        let setup = loop {
            if let Some(Ok(Message::Text(t))) = ws.next().await {
                break serde_json::from_str::<Value>(t.as_str()).unwrap();
            }
        };
        got.push(setup);
        let reply = json!({"setupComplete": {}});
        ws.send(Message::text(reply.to_string())).await.unwrap();
        let call = json!({"toolCall": {"functionCalls": [
            {"id": "c1", "name": "find", "args": {"target": "search field"}}
        ]}});
        ws.send(Message::text(call.to_string())).await.unwrap();
        loop {
            let Some(Ok(Message::Text(t))) = ws.next().await else {
                break;
            };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            let done = v.get("toolResponse").is_some();
            got.push(v);
            if done {
                break;
            }
        }
        ws.close(None).await.unwrap();
        got
    });
    let mut cfg = config("fake:search");
    cfg.live_provider = "gemini-live:gemini-4-live".into();
    let env: BTreeMap<String, String> = [
        ("GEMINI_API_KEY".to_string(), "gk-live-test-key".to_string()),
        ("FREEFALL_GEMINI_BASE_URL".to_string(), format!("http://{addr}/v1beta")),
    ]
    .into_iter()
    .collect();
    let mut c = Client::with_env(cfg, json!({}), env).await;
    send(&mut c.ws, "live.start", json!({})).await;
    let on = c.until("live.state", |_| true).await;
    assert_eq!(on["on"], true, "{on}");
    assert_eq!(on["provider"], "gemini-live:gemini-4-live");
    assert_eq!(on["fps"], 1.0);
    let off = c.until("live.state", |d| d["on"] == false).await;
    assert_eq!(off["error"], "live session closed", "{off}");
    assert!(c.s.live().is_none());
    assert!(c.seen.ax_queries >= 1);

    let got = provider.await.unwrap();
    let names: Vec<&str> = got[0]["setup"]["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"find") && names.contains(&"act"), "{names:?}");
    let response = &got.last().unwrap()["toolResponse"]["functionResponses"][0];
    assert_eq!(response["id"], "c1");
    assert_eq!(response["response"]["found"], true, "{response}");
}
