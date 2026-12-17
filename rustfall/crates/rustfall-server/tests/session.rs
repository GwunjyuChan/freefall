//! Sessions over real loopback WebSocket frames, as tests/test_server.py
//! runs the Python brain: scripted planner, fake decider, no network
//! beyond 127.0.0.1 and no OS input.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustfall_brain::screen::FrameSource;
use rustfall_config::Config;
use rustfall_llm::adapters::fake::FakeProvider;
use rustfall_server::protocol::{MediaHeader, pack_media};
use rustfall_server::session::ProviderFactory;
use rustfall_server::{Hub, Out, ServerConfig, Session, SessionError};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Ws = WebSocketStream<TcpStream>;

/// A Mac delete shortcut the gate always asks about.
const DELETE: &str = "press cmd+delete";

fn jpeg(rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(128, 96, image::Rgb(rgb));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Jpeg)
        .unwrap();
    buf.into_inner()
}

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];

fn frame(seq: u32, rgb: [u8; 3]) -> Vec<u8> {
    pack_media(MediaHeader { kind: 1, ts: 0.5, seq }, &jpeg(rgb))
}

fn config() -> Config {
    Config {
        provider: "fake".into(),
        decider: "fake".into(),
        stt: "fake:search".into(),
        ..Config::default()
    }
}

fn scripted(scripts: &[&str]) -> Option<ProviderFactory> {
    let scripts: Vec<String> = scripts.iter().map(|s| s.to_string()).collect();
    Some(Box::new(move || {
        Box::new(FakeProvider::scripted(scripts.clone(), 5, Duration::ZERO))
    }))
}

fn server_config(cfg: Config, env: &[(&str, &str)], provider: Option<ProviderFactory>) -> Arc<ServerConfig> {
    let env: BTreeMap<String, String> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    Arc::new(ServerConfig {
        cfg,
        env: Box::new(env),
        provider,
        pointer: None,
    })
}

async fn listen(cfg: Arc<ServerConfig>) -> (Arc<Hub>, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hub = Hub::new(cfg);
    tokio::spawn(hub.clone().serve(listener));
    (hub, addr)
}

async fn connect(addr: SocketAddr) -> Ws {
    let stream = TcpStream::connect(addr).await.unwrap();
    tokio_tungstenite::client_async(format!("ws://{addr}/v1/session"), stream)
        .await
        .unwrap()
        .0
}

async fn send(ws: &mut Ws, kind: &str, data: Value) {
    let text = json!({"type": kind, "data": data}).to_string();
    ws.send(Message::text(text)).await.unwrap();
}

/// The next event of `kind` whose data has `fields`. Never skips a command
/// the client would have to acknowledge.
async fn until(ws: &mut Ws, kind: &str, fields: Value) -> Value {
    let want = fields.as_object().cloned().unwrap_or_default();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = ws.next().await.expect("connection open").expect("a frame");
            let Message::Text(t) = msg else { continue };
            let event: Value = serde_json::from_str(t.as_str()).unwrap();
            assert!(event["session"].is_string() && event["id"].is_string() && event["ts"].as_f64().unwrap() >= 0.0);
            let data = &event["data"];
            if event["type"] == kind && want.iter().all(|(k, v)| data.get(k) == Some(v)) {
                return data.clone();
            }
            assert_ne!(event["type"], "computer.commands", "skipped {event}");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} {fields}"))
}

struct Client {
    ws: Ws,
    s: Arc<Session>,
    _hub: Arc<Hub>,
}

async fn client_with(cfg: Arc<ServerConfig>, mode: &str, create: Value) -> Client {
    let (hub, addr) = listen(cfg).await;
    let mut ws = connect(addr).await;
    let mut data = json!({"mode": mode, "modes": ["dry-run", "background", "drive"]});
    if let (Some(d), Some(extra)) = (data.as_object_mut(), create.as_object()) {
        d.extend(extra.clone());
    }
    send(&mut ws, "session.create", data).await;
    until(&mut ws, "session.created", json!({"brain": "freefall/0.2"})).await;
    until(&mut ws, "computer.label.updated", json!({"label": "Listening"})).await;
    ws.send(Message::binary(frame(17, WHITE))).await.unwrap();
    send(&mut ws, "media.frame.meta", json!({"seq": 17, "display": 7})).await;
    let s = loop {
        if let Some(s) = hub.sessions().pop()
            && s.ring.seq() == Some(17)
        {
            break s;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    Client { ws, s, _hub: hub }
}

async fn client(mode: &str, create: Value, provider: Option<ProviderFactory>) -> Client {
    client_with(server_config(config(), &[], provider), mode, create).await
}

async fn ack(ws: &mut Ws, c: &Value, ok: bool) {
    let error = if ok { "" } else { "stale_target" };
    send(
        ws,
        "computer.command.results",
        json!({"results": [{"cmd_id": c["cmd_id"], "at": 1, "ok": ok, "error": error}]}),
    )
    .await;
}

async fn command(ws: &mut Ws) -> Value {
    until(ws, "computer.commands", json!({})).await["cmds"][0].clone()
}

/// Direct lines through the session's gate and client (MCP act, Insert).
fn act(s: &Arc<Session>, lines: &[&str]) -> tokio::task::JoinHandle<Vec<String>> {
    let b = s.brain(false).unwrap();
    let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    tokio::spawn(async move { b.raw(&lines).await.unwrap() })
}

#[tokio::test]
async fn a_typed_task_streams_lines_with_targets_and_clocks() {
    let mut c = client("dry-run", json!({}), scripted(&["click 4 6\ndone \"ok\"\n"])).await;
    send(&mut c.ws, "input.text.append", json!({"text": "search"})).await;
    until(&mut c.ws, "task.updated", json!({"title": "search"})).await;
    until(&mut c.ws, "computer.safety.started", json!({})).await;
    until(&mut c.ws, "computer.safety.finished", json!({"outcome": "allow"})).await;
    let cmd = command(&mut c.ws).await;
    assert_eq!(cmd["seq"], 17);
    assert_eq!(cmd["target"], json!({"x": 4, "y": 6, "display": 7}));
    assert_eq!(cmd["mode"], "dry-run");
    ack(&mut c.ws, &cmd, true).await;
    assert!(
        until(&mut c.ws, "clock.report", json!({})).await["disp"]
            .as_f64()
            .unwrap()
            >= 0.0
    );
    let done = command(&mut c.ws).await;
    assert_eq!(done["line"], "done \"ok\"");
    ack(&mut c.ws, &done, true).await;
    until(&mut c.ws, "task.updated", json!({"state": "done", "origin": "user"})).await;
    until(&mut c.ws, "computer.label.updated", json!({"label": "Listening"})).await;
}

#[tokio::test]
async fn a_nack_stops_the_task_and_the_next_one_waits_for_a_fresh_frame() {
    let mut c = client("dry-run", json!({}), None).await;
    send(&mut c.ws, "input.text.append", json!({"text": "test"})).await;
    command(&mut c.ws).await;
    send(
        &mut c.ws,
        "computer.input.nack",
        json!({"scope": "user-input", "cmd_ids": []}),
    )
    .await;
    until(&mut c.ws, "computer.label.updated", json!({"label": "Paused"})).await;
    until(&mut c.ws, "task.updated", json!({"state": "stopped"})).await;
    assert_eq!(c.s.pending_len(), 0);
    assert!(!c.s.busy());
    send(&mut c.ws, "input.text.append", json!({"text": "retry"})).await;
    until(&mut c.ws, "computer.label.updated", json!({"label": "Thinking"})).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    c.ws.send(Message::binary(frame(18, WHITE))).await.unwrap();
    assert_eq!(command(&mut c.ws).await["seq"], 18);
}

#[tokio::test]
async fn a_held_modifier_runs_without_confirmation_but_delete_asks() {
    let mut c = client("background", json!({"platform": "macos"}), None).await;
    // Holding keys is not irreversible: no prompt.
    let lines = ["hold cmd", "press q", "release cmd"];
    let work = act(&c.s, &lines);
    for line in lines {
        let cmd = command(&mut c.ws).await;
        assert_eq!(cmd["line"], line);
        assert_eq!(cmd["mode"], "background");
        ack(&mut c.ws, &cmd, true).await;
    }
    let done = work.await.unwrap();
    assert!(done.iter().all(|r| !r.contains("denied")), "{done:?}");
    assert!(c.s.held_keys().is_empty());
    // Deleting still asks, and a no is a no.
    let work = act(&c.s, &[DELETE]);
    // The client sees the gate's verdict before the question.
    until(&mut c.ws, "computer.safety.finished", json!({"outcome": "confirm"})).await;
    let q = until(&mut c.ws, "confirm.request", json!({})).await;
    assert_eq!(q["countdown_s"], 60);
    send(
        &mut c.ws,
        "confirm.reply",
        json!({"confirm_id": q["confirm_id"], "approved": false}),
    )
    .await;
    let done = work.await.unwrap();
    assert!(done.last().unwrap().contains("denied"), "{done:?}");
}

#[tokio::test]
async fn a_key_the_client_reports_held_counts_for_the_gate() {
    let mut c = client("background", json!({"platform": "macos"}), None).await;
    // `press delete` under a reported cmd asks like `press cmd+delete`.
    send(&mut c.ws, "client.state", json!({"held": ["cmd"]})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let work = act(&c.s, &["press delete"]);
    let q = until(&mut c.ws, "confirm.request", json!({})).await;
    send(
        &mut c.ws,
        "confirm.reply",
        json!({"confirm_id": q["confirm_id"], "approved": false}),
    )
    .await;
    assert!(work.await.unwrap()[0].contains("denied"));
}

#[tokio::test]
async fn confirmations_off_never_asks() {
    let mut c = client("background", json!({"platform": "macos", "confirmations": false}), None).await;
    let work = act(&c.s, &[DELETE]);
    let cmd = command(&mut c.ws).await;
    assert_eq!(cmd["line"], DELETE);
    ack(&mut c.ws, &cmd, true).await;
    assert_eq!(work.await.unwrap(), vec![format!("{DELETE} (ok)")]);
}

#[tokio::test]
async fn an_approved_line_runs_and_task_events_drive_the_list() {
    let cfg = Config {
        provider: "openrouter:test/planner".into(),
        ..config()
    };
    // A stand-in planner under a real-looking spec: a task's start checks that a key is set.
    let stand_in: ProviderFactory = Box::new(|| Box::new(FakeProvider::new("")));
    let sc = server_config(cfg, &[("OPENROUTER_API_KEY", "test-key")], Some(stand_in));
    let mut c = client_with(sc, "background", json!({"platform": "macos"})).await;
    let work = act(&c.s, &[DELETE]);
    let q = until(&mut c.ws, "confirm.request", json!({})).await;
    assert!(q["summary"].as_str().unwrap().contains("cmd+delete"), "{q}");
    send(
        &mut c.ws,
        "confirm.reply",
        json!({"confirm_id": q["confirm_id"], "approved": true}),
    )
    .await;
    let cmd = command(&mut c.ws).await;
    assert_eq!(
        (cmd["mode"].as_str(), cmd["frame_seq"].as_u64()),
        (Some("background"), Some(17))
    );
    ack(&mut c.ws, &cmd, true).await;
    assert_eq!(work.await.unwrap(), vec![format!("{DELETE} (ok)")]);
    let task = c.s.tasks.lock().unwrap().add("one", false).unwrap();
    send(&mut c.ws, "task.dismiss", json!({"task_id": task.id})).await;
    until(
        &mut c.ws,
        "task.updated",
        json!({"task_id": task.id, "state": "stopped"}),
    )
    .await;
    send(&mut c.ws, "task.activate", json!({"task_id": task.id})).await;
    until(
        &mut c.ws,
        "task.updated",
        json!({"task_id": task.id, "state": "active", "origin": "model"}),
    )
    .await;
    command(&mut c.ws).await;
    send(&mut c.ws, "task.finish", json!({"task_id": task.id})).await;
    until(&mut c.ws, "task.updated", json!({"task_id": task.id, "state": "done"})).await;
}

#[tokio::test]
async fn a_stale_target_replans_on_the_new_frame() {
    let mut c = client(
        "dry-run",
        json!({}),
        scripted(&["click 2 3\npress space\n", "done \"new\"\n"]),
    )
    .await;
    send(&mut c.ws, "input.text.append", json!({"text": "test"})).await;
    let cmd = command(&mut c.ws).await;
    c.ws.send(Message::binary(frame(18, RED))).await.unwrap();
    ack(&mut c.ws, &cmd, false).await;
    let cmd = command(&mut c.ws).await;
    assert_eq!(
        (cmd["seq"].as_u64(), cmd["line"].as_str()),
        (Some(18), Some("done \"new\""))
    );
    ack(&mut c.ws, &cmd, true).await;
    until(&mut c.ws, "task.updated", json!({"state": "done"})).await;
}

#[tokio::test]
async fn drive_consent_and_focus_text_stay_out_of_planner_hints() {
    let mut c = client("dry-run", json!({}), None).await;
    let focus = json!({"role": "button", "title": "Delete everything"});
    send(
        &mut c.ws,
        "client.state",
        json!({"drive_consent": false, "frontmost_app": "Notes", "ax_focus": focus}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let hints = c.s.brain(false).unwrap().hints().join("\n");
    assert!(
        !hints.contains("drive_consent") && !hints.contains("Delete everything"),
        "{hints}"
    );
    assert!(hints.contains("Notes"), "{hints}");
}

#[tokio::test]
async fn inspect_draws_an_overlay_and_say_speaks() {
    let mut c = client("dry-run", json!({}), None).await;
    let work = act(&c.s, &["inspect 1 2 30 40", "say \"look\""]);
    let ink = until(&mut c.ws, "ink.draw", json!({"shape": "rect"})).await;
    assert_eq!(ink["params"]["w"], 30);
    let cmd = command(&mut c.ws).await;
    ack(&mut c.ws, &cmd, true).await;
    until(&mut c.ws, "say", json!({"text": "look"})).await;
    let cmd = command(&mut c.ws).await;
    ack(&mut c.ws, &cmd, true).await;
    assert_eq!(work.await.unwrap().len(), 2);
}

#[tokio::test]
async fn malformed_events_and_media_do_not_end_the_session() {
    let mut c = client("dry-run", json!({}), None).await;
    let nan = pack_media(
        MediaHeader {
            kind: 1,
            ts: f64::NAN,
            seq: 18,
        },
        &jpeg(WHITE),
    );
    let bad: Vec<Message> = vec![
        Message::binary(b"bad".to_vec()),
        Message::binary(nan),
        Message::text(r#"{"type":"client.state","data":{"held":null}}"#),
        Message::text(r#"{"type":"client.state","data":[]}"#),
        Message::text("[".repeat(2000) + &"]".repeat(2000)),
        Message::binary(frame(16, WHITE)),
        Message::binary(pack_media(
            MediaHeader {
                kind: 2,
                ts: 1.0,
                seq: 2,
            },
            b"x",
        )),
        Message::binary(pack_media(
            MediaHeader {
                kind: 1,
                ts: 1.0,
                seq: 18,
            },
            b"bad",
        )),
        Message::text(r#"{"type":"no.such.event","data":{}}"#),
        Message::text(r#"{"type":"task.finish","data":{"task_id":999}}"#),
    ];
    for msg in bad {
        c.ws.send(msg).await.unwrap();
        let e = until(&mut c.ws, "error", json!({"code": "bad_event"})).await;
        assert_eq!(e["message"], "Invalid event or busy session");
    }
    c.ws.send(Message::binary(frame(18, WHITE))).await.unwrap();
    send(&mut c.ws, "input.text.append", json!({"text": "continue"})).await;
    assert_eq!(command(&mut c.ws).await["seq"], 18);
}

#[tokio::test]
async fn a_second_task_while_one_runs_is_busy() {
    let mut c = client("dry-run", json!({}), None).await;
    send(&mut c.ws, "input.text.append", json!({"text": "one"})).await;
    command(&mut c.ws).await;
    send(&mut c.ws, "input.text.append", json!({"text": "two"})).await;
    until(&mut c.ws, "error", json!({"code": "bad_event"})).await;
}

#[tokio::test]
async fn a_planner_without_its_key_says_which_key() {
    let cfg = Config {
        provider: "openrouter:google/gemini-3.1-flash-lite".into(),
        ..config()
    };
    let mut c = client_with(server_config(cfg, &[], None), "dry-run", json!({})).await;
    send(
        &mut c.ws,
        "input.text.append",
        json!({"text": "open notes and write hi"}),
    )
    .await;
    let e = until(&mut c.ws, "error", json!({"code": "missing_key"})).await;
    assert_eq!(
        e["message"],
        "No key for OpenRouter. Add it in Settings > Models, or set OPENROUTER_API_KEY."
    );
}

#[tokio::test]
async fn the_scripted_demo_never_acts_outside_dry_run() {
    let mut c = client("background", json!({}), None).await;
    send(
        &mut c.ws,
        "input.text.append",
        json!({"text": "open notes and write hi"}),
    )
    .await;
    let e = until(&mut c.ws, "error", json!({"code": "dry_run_only"})).await;
    assert!(e["message"].as_str().unwrap().starts_with("The Demo model is scripted"));
}

#[tokio::test]
async fn push_to_talk_over_the_cap_says_so() {
    let mut c = client("dry-run", json!({}), None).await;
    let chunk = b"\x00\x10\x00\xf0".repeat(12_000); // 1 s
    for i in 0..121u32 {
        let msg = pack_media(
            MediaHeader {
                kind: 2,
                ts: f64::from(i),
                seq: i + 1,
            },
            &chunk,
        );
        c.ws.send(Message::binary(msg)).await.unwrap();
    }
    send(&mut c.ws, "input.audio.end", json!({})).await;
    let e = until(&mut c.ws, "error", json!({"code": "audio"})).await;
    assert_eq!(
        e["message"],
        "That push to talk ran past 120 s, the most Freefall transcribes at a time. Nothing was sent. Say it in \
         shorter parts, or type it."
    );
    send(&mut c.ws, "input.audio.end", json!({})).await;
    until(&mut c.ws, "error", json!({"code": "audio_empty"})).await;
}

#[tokio::test]
async fn errors_follow_the_app_language_and_labels_stay_english() {
    async fn session(env: &[(&str, &str)], create: Value) -> (Arc<Hub>, Ws, Value) {
        let (hub, addr) = listen(server_config(config(), env, None)).await;
        let mut ws = connect(addr).await;
        let mut data = json!({"mode": "dry-run", "modes": ["dry-run"]});
        data.as_object_mut()
            .unwrap()
            .extend(create.as_object().unwrap().clone());
        send(&mut ws, "session.create", data).await;
        let created = until(&mut ws, "session.created", json!({})).await;
        // A state the app compares, never translated.
        until(&mut ws, "computer.label.updated", json!({"label": "Listening"})).await;
        (hub, ws, created)
    }
    async fn no_audio(ws: &mut Ws) -> Value {
        send(ws, "input.audio.end", json!({})).await;
        until(ws, "error", json!({"code": "audio_empty"})).await["message"].clone()
    }
    let (_hub, mut ws, created) = session(&[], json!({"ui_language": "zh-Hans"})).await;
    assert_eq!(created["ui_language"], "zh-Hans");
    assert_eq!(no_audio(&mut ws).await, "没有录到声音：请按住说话键");
    send(&mut ws, "no.such.event", json!({})).await;
    let e = until(&mut ws, "error", json!({"code": "bad_event"})).await;
    assert_eq!(e["message"], "事件无效，或会话正忙");

    // No language from the app: the brain's system locale, unless the app names one.
    let (_hub, mut ws, created) = session(&[("LANG", "zh_CN.UTF-8")], json!({})).await;
    assert_eq!(created["ui_language"], "zh-Hans");
    assert_eq!(no_audio(&mut ws).await, "没有录到声音：请按住说话键");
    let (_hub, mut ws, created) = session(&[("LANG", "zh_CN.UTF-8")], json!({"ui_language": "en-US"})).await;
    assert_eq!(created["ui_language"], "en");
    assert_eq!(no_audio(&mut ws).await, "No audio: hold the talk keys");
    let (_hub, mut ws, created) = session(&[], json!({"ui_language": "tlh"})).await;
    assert_eq!(created["ui_language"], "en");
    assert_eq!(no_audio(&mut ws).await, "No audio: hold the talk keys");
}

#[tokio::test]
async fn browsers_and_bad_handshakes_are_refused() {
    let (_hub, addr) = listen(server_config(config(), &[], None)).await;
    let mut req = format!("ws://{addr}/v1/session").into_client_request().unwrap();
    req.headers_mut()
        .insert("Origin", "https://example.invalid".parse().unwrap());
    let stream = TcpStream::connect(addr).await.unwrap();
    match tokio_tungstenite::client_async(req, stream).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 403),
        other => panic!("browser origin accepted: {:?}", other.map(|_| ())),
    }
    for first in [
        "{}".to_string(),
        r#"{"type":"session.create","data":null}"#.into(),
        "[".repeat(2000),
        r#"{"type":"session.create","data":{"mode":"drive","modes":["drive"]}}"#.into(),
    ] {
        let mut ws = connect(addr).await;
        ws.send(Message::text(first.clone())).await.unwrap();
        let close = loop {
            match ws.next().await {
                Some(Ok(Message::Close(f))) => break f,
                Some(Ok(_)) => continue,
                other => panic!("{first}: {other:?}"),
            }
        };
        assert_eq!(u16::from(close.unwrap().code), 1008, "{first}");
    }
    // The wrong path closes the same way.
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(format!("ws://{addr}/other"), stream)
        .await
        .unwrap();
    match ws.next().await {
        Some(Ok(Message::Close(Some(f)))) => assert_eq!(u16::from(f.code), 1008),
        other => panic!("{other:?}"),
    }
}

fn standalone(cfg: Config) -> Arc<Session> {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<Out>();
    Session::new(server_config(cfg, &[], None), tx)
}

#[tokio::test]
async fn session_create_rejects_malformed_displays() {
    for display in [
        json!({}),
        json!(1),
        json!({"id": true}),
        json!({"id": -1}),
        json!({"id": 4294967296u64}),
    ] {
        let s = standalone(config());
        let data = json!({"modes": ["dry-run"], "displays": [display]});
        let err = s.create(data.as_object().unwrap()).unwrap_err();
        assert!(matches!(err, SessionError::Bad(_)), "{display}");
    }
}

#[tokio::test]
async fn risk_check_off_applies_to_dry_runs_only() {
    let cfg = Config {
        risk_check: "off".into(),
        ..config()
    };
    let s = standalone(cfg.clone());
    let b = s.brain(false).unwrap();
    assert_eq!(b.gate.mode, "off");
    assert!(!b.gate.live);
    for mode in ["background", "drive"] {
        let s = standalone(cfg.clone());
        let data = json!({"mode": mode, "modes": [mode], "drive_consent": true});
        s.create(data.as_object().unwrap()).unwrap();
        let b = s.brain(false).unwrap();
        // A config file must not turn off the send/delete/pay check when input is real.
        assert_eq!(b.gate.mode, "mutating", "{mode}");
        assert!(b.gate.live, "{mode}");
    }
}

#[tokio::test]
async fn a_line_is_stale_only_when_its_region_changed_and_time_passed() {
    use rustfall_brain::commands::{Bounds, Parsed, keys::KeyHost, parse_line};
    use rustfall_server::sink::stale;
    let s = standalone(config());
    s.media(&frame(17, WHITE)).unwrap();
    let old = s.ring.newest().unwrap();
    let Some(Parsed::Command(cmd)) = parse_line(
        "click 5 5",
        Bounds {
            width: Some(128),
            height: Some(96),
        },
        0,
        None,
        KeyHost::local(),
    ) else {
        panic!()
    };
    s.media(&frame(18, WHITE)).unwrap();
    let new = s.ring.newest().unwrap();
    assert!(!stale(&cmd, &old, Some(&new), old.t + 2.0));
    s.media(&frame(19, RED)).unwrap();
    let red = s.ring.newest().unwrap();
    assert!(!stale(&cmd, &old, Some(&red), old.t + 1.0));
    assert!(stale(&cmd, &old, Some(&red), old.t + 2.0));
}

#[tokio::test]
async fn instant_commands_run_without_a_model_or_its_key() {
    // No key for this planner: an instant command never calls it.
    let cfg = Config {
        provider: "openrouter:google/gemini-3.1-flash-lite".into(),
        ..config()
    };
    // A Mac client: zoom is cmd there (ctrl on Windows and Linux).
    let mut c = client_with(server_config(cfg, &[], None), "dry-run", json!({"platform": "macos"})).await;
    for (text, line) in [
        ("scroll down", "scroll 64 48 0 360"),
        ("again", "scroll 64 48 0 360"),
        ("a little more", "scroll 64 48 0 180"),
        ("zoom in", "press cmd+="),
    ] {
        send(&mut c.ws, "input.text.append", json!({"text": text})).await;
        until(&mut c.ws, "task.updated", json!({"title": text})).await;
        let cmd = command(&mut c.ws).await;
        assert_eq!(cmd["line"], line, "{text}");
        ack(&mut c.ws, &cmd, true).await;
        until(&mut c.ws, "task.updated", json!({"title": text, "state": "done"})).await;
        until(&mut c.ws, "computer.label.updated", json!({"label": "Listening"})).await;
    }
}

#[tokio::test]
async fn an_instant_click_needs_the_pointer_over_the_frame() {
    let mut c = client("dry-run", json!({}), None).await;
    send(&mut c.ws, "input.text.append", json!({"text": "click"})).await;
    let e = until(&mut c.ws, "error", json!({"code": "instant"})).await;
    assert!(e["message"].as_str().unwrap().starts_with("Point at what to click"));
}

#[tokio::test]
async fn an_instant_command_the_client_refuses_says_why() {
    let mut c = client("dry-run", json!({}), None).await;
    send(&mut c.ws, "input.text.append", json!({"text": "next tab"})).await;
    let cmd = command(&mut c.ws).await;
    assert_eq!(cmd["line"], "press control+tab");
    ack(&mut c.ws, &cmd, false).await;
    // A stale target waits for the next frame before the run ends.
    c.ws.send(Message::binary(frame(18, RED))).await.unwrap();
    let e = until(&mut c.ws, "error", json!({"code": "instant"})).await;
    assert_eq!(e["message"], "“next tab” did not run: the screen changed; try again");
}

fn table() -> Value {
    json!({"table": "t1", "frame_seq": 17, "frame": [128, 96], "elements": [
        {"n": 1, "role": "AXCheckBox", "x": 10, "y": 10, "w": 20, "h": 10, "title": "Bold"},
    ]})
}

#[tokio::test]
async fn element_tables_come_only_from_a_target_app_client() {
    let mut c = client("dry-run", json!({}), None).await;
    send(&mut c.ws, "ax.elements", table()).await;
    until(&mut c.ws, "error", json!({"code": "bad_event"})).await;
    assert!(c.s.elements.latest().is_none());
}

#[tokio::test]
async fn element_commands_run_on_the_latest_table() {
    let mut c = client("dry-run", json!({"target_app": "Notes"}), None).await;
    send(&mut c.ws, "ax.elements", table()).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while c.s.elements.latest().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let run = act(&c.s, &["press #1"]);
    let cmd = command(&mut c.ws).await;
    assert_eq!(cmd["line"], "press #1");
    ack(&mut c.ws, &cmd, true).await;
    assert_eq!(run.await.unwrap(), ["press #1 (ok)"]);
}

#[test]
fn the_pointer_maps_into_the_frame_or_nowhere() {
    use rustfall_server::session::pointer_in_frame;
    let image = rustfall_llm::Frame {
        jpeg: Arc::new(vec![]),
        width: 128,
        height: 96,
    };
    let mut f = rustfall_brain::screen::ScreenFrame::new(image, 0.0);
    let displays = BTreeMap::from([(
        7,
        json!({"id": 7, "origin": [100, 0], "width_pt": 256, "height_pt": 192}),
    )]);
    f.meta.insert("display".into(), json!(7));
    assert_eq!(pointer_in_frame(228.0, 96.0, &f, &displays), Some((64, 48)));
    assert_eq!(pointer_in_frame(99.0, 96.0, &f, &displays), None);
    assert_eq!(pointer_in_frame(f64::NAN, 96.0, &f, &displays), None);
    f.meta.insert("region".into(), json!([0, 0, 128, 96]));
    assert_eq!(pointer_in_frame(127.5, 0.0, &f, &displays), Some((127, 0)));
    assert_eq!(pointer_in_frame(128.0, 0.0, &f, &displays), None);
}

#[tokio::test]
async fn guide_shows_and_answers_but_never_acts() {
    let script = "answer \"Open Settings\"\nclick 5 5\npoint 10 10 \"here\"\n";
    let create = json!({"capabilities": ["draw"], "modes": ["dry-run", "guide"]});
    let mut c = client("guide", create, scripted(&[script, script])).await;
    send(
        &mut c.ws,
        "input.text.append",
        json!({"text": "how do I turn on dark mode?"}),
    )
    .await;
    let answer = command(&mut c.ws).await;
    assert_eq!(answer["line"], "answer \"Open Settings\"");
    assert_eq!(answer["mode"], "guide");
    ack(&mut c.ws, &answer, true).await;
    // The click is refused before it gets a command id; the point still goes out.
    let point = command(&mut c.ws).await;
    assert_eq!(point["line"], "point 10 10 \"here\"");
    ack(&mut c.ws, &point, true).await;
    let done = until(&mut c.ws, "task.updated", json!({"state": "done"})).await;
    let notes = done["notes"].to_string();
    assert!(notes.contains("Open Settings"), "{notes}");
    until(&mut c.ws, "computer.label.updated", json!({"label": "Listening"})).await;
    // A follow-up sees the earlier question and what was shown.
    let hints = c.s.brain(true).unwrap().hints().join("\n");
    assert!(
        hints.contains("User asked: 'how do I turn on dark mode?'; you answered: "),
        "{hints}"
    );
    assert!(hints.contains("click 5 5 (refused: guide mode never acts)"), "{hints}");
}

fn mail_table(seq: u64) -> Value {
    json!({"table": format!("t{seq}"), "frame_seq": seq, "frame": [128, 96], "elements": [
        {"n": 1, "role": "AXButton", "x": 10, "y": 10, "w": 20, "h": 10, "title": "Compose"},
    ]})
}

async fn mail_client(provider: Option<ProviderFactory>) -> Client {
    let create = json!({"target_app": "Mail", "capabilities": ["routines"]});
    let mut c = client("dry-run", create, provider).await;
    send(&mut c.ws, "ax.elements", mail_table(17)).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while c.s.elements.latest().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    c
}

#[tokio::test]
async fn a_finished_task_offers_its_element_steps_as_a_routine() {
    let mut c = mail_client(scripted(&["press #1\ndone \"composed\"\n"])).await;
    send(&mut c.ws, "input.text.append", json!({"text": "write to Jev"})).await;
    let press = command(&mut c.ws).await;
    assert_eq!(press["line"], "press #1");
    ack(&mut c.ws, &press, true).await;
    let done = command(&mut c.ws).await;
    ack(&mut c.ws, &done, true).await;
    let t = until(&mut c.ws, "task.updated", json!({"state": "done"})).await;
    assert_eq!(
        t["routine"],
        json!({"request": "write to Jev", "target": "Mail",
               "steps": [{"action": "press", "role": "AXButton", "label": "Compose"}]})
    );
}

#[tokio::test]
async fn a_named_routine_replays_on_the_live_table_without_a_model() {
    // The planner would write nothing useful: the replay never calls it.
    let mut c = mail_client(scripted(&["say \"no\"\n"])).await;
    let plan = json!({"request": "write to Jev", "target": "Mail",
                      "steps": [{"action": "press", "role": "AXButton", "label": "Compose"}]});
    send(
        &mut c.ws,
        "routines.set",
        json!({"routines": [{"name": "Compose", "plan": plan}]}),
    )
    .await;
    send(
        &mut c.ws,
        "input.text.append",
        json!({"text": "unknown", "routine_only": true}),
    )
    .await;
    until(&mut c.ws, "error", json!({"code": "bad_event"})).await;
    send(
        &mut c.ws,
        "input.text.append",
        json!({"text": "run compose", "routine_only": true}),
    )
    .await;
    let press = command(&mut c.ws).await;
    assert_eq!(press["line"], "press #1");
    ack(&mut c.ws, &press, true).await;
    let t = until(&mut c.ws, "task.updated", json!({"state": "done"})).await;
    assert_eq!(t["notes"], json!(["Routine finished"]));
}

/// One request over the loopback control port whose endpoint file is `path`.
async fn control(path: &std::path::Path, mut req: Value, with_token: bool) -> Value {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let endpoint: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    if with_token {
        req["token"] = endpoint["token"].clone();
    }
    let port = endpoint["port"].as_u64().unwrap() as u16;
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(format!("{req}\n").as_bytes()).await.unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rustfall-control-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("control.json")
}

#[tokio::test]
async fn the_control_channel_needs_its_token_and_reaches_the_one_session() {
    use rustfall_server::control::start_tcp;
    let offline_hub = Hub::new(server_config(config(), &[], None));
    let path = scratch("offline");
    let ctl = start_tcp(offline_hub, path.clone()).await.unwrap();
    assert_eq!(
        control(&path, json!({"op": "tasks"}), true).await,
        json!({"offline": true})
    );
    drop(ctl);
    assert!(!path.exists(), "the endpoint file goes away with the channel");

    let mut c = client("dry-run", json!({}), None).await;
    let path = scratch("session");
    let _ctl = start_tcp(c._hub.clone(), path.clone()).await.unwrap();
    assert_eq!(
        control(&path, json!({"op": "tasks"}), false).await,
        json!({"error": "unauthorized"})
    );
    assert_eq!(control(&path, json!({"op": "tasks"}), true).await, json!({"value": []}));
    assert_eq!(
        control(&path, json!({"op": "nope"}), true).await,
        json!({"error": "unknown operation"})
    );
    let seen = control(&path, json!({"op": "observe"}), true).await;
    assert_eq!(seen["value"]["seq"], 17);
    assert!(seen["value"]["jpeg"].as_str().unwrap().starts_with("/9j/"));
    let mode = control(&path, json!({"op": "set_mode", "mode": "background"}), true).await;
    assert_eq!(mode, json!({"value": {"mode": "background"}}));
    control(&path, json!({"op": "set_mode", "mode": "dry-run"}), true).await;

    let decided = control(
        &path,
        json!({"op": "decide", "questions": [{"name": "q", "kind": "predicate", "instructions": "Is it white?"}]}),
        true,
    )
    .await;
    assert_eq!(decided["value"][0]["name"], "q", "{decided}");
    assert!(decided["value"][0]["probability"].is_number(), "{decided}");

    let p = path.clone();
    let act = tokio::spawn(async move { control(&p, json!({"op": "act", "lines": ["click 4 6"]}), true).await });
    let cmd = command(&mut c.ws).await;
    assert_eq!(cmd["line"], "click 4 6");
    ack(&mut c.ws, &cmd, true).await;
    let done = act.await.unwrap();
    assert_eq!(done["value"][0], "click 4 6 (ok)", "{done}");

    let started = control(
        &path,
        json!({"op": "run_task", "text": "open notes and write hi"}),
        true,
    )
    .await;
    let id = started["value"]["task_id"].as_i64().unwrap();
    assert_eq!(started["value"]["origin"], "model");
    let status = control(&path, json!({"op": "task_status", "id": id}), true).await;
    assert_eq!(status["value"]["title"], "open notes and write hi");
    assert_eq!(
        control(&path, json!({"op": "stop"}), true).await,
        json!({"value": {"stopped": true}})
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_unix_control_socket_answers_one_request_per_connection() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let c = client("dry-run", json!({}), None).await;
    let path = scratch("unix").with_extension("sock");
    let _ctl = rustfall_server::control::start_unix(c._hub.clone(), path.clone())
        .await
        .unwrap();
    let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
    stream.write_all(b"{\"op\": \"tasks\"}\n").await.unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"value": []}));
}

/// Runs its lines through the session brain (tests/test_pointer.py).
struct ScriptedPointer {
    lines: Vec<&'static str>,
    calls: std::sync::Mutex<Vec<(String, bool)>>,
}

impl rustfall_brain::point::Pointer for ScriptedPointer {
    fn name(&self) -> &str {
        "scripted"
    }

    fn point<'a>(
        &'a self,
        instruction: &'a str,
        _frames: &'a dyn FrameSource,
        dispatch: &'a rustfall_brain::point::Dispatch<'a>,
        _should_stop: &'a rustfall_brain::point::ShouldStop<'a>,
        stop_after_press: bool,
    ) -> rustfall_brain::point::PointFuture<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((instruction.to_string(), stop_after_press));
            for line in &self.lines {
                if !dispatch(line.to_string()).await {
                    return rustfall_brain::point::PointResult::new("stopped", "denied");
                }
            }
            rustfall_brain::point::PointResult::new("done", "")
        })
    }
}

#[tokio::test]
async fn a_background_point_line_goes_through_the_gate_and_the_client_line_by_line() {
    let pointer = Arc::new(ScriptedPointer {
        lines: vec!["move 50 40", "click 100 80"],
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let made = pointer.clone();
    let mut sc = ServerConfig::new(config(), Box::new(BTreeMap::<String, String>::new()));
    sc.pointer = Some(Box::new(move || {
        made.clone() as Arc<dyn rustfall_brain::point::Pointer>
    }));
    let create = json!({"target_app": "FixtureApp", "capture": "app", "platform": "macos"});
    let mut c = client_with(Arc::new(sc), "background", create).await;
    let work = act(&c.s, &["point \"Click the Search button\""]);
    let (mut sent, mut safety) = (Vec::new(), 0);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !work.is_finished() {
            let Ok(Some(Ok(Message::Text(t)))) = tokio::time::timeout(Duration::from_millis(200), c.ws.next()).await
            else {
                continue;
            };
            let event: Value = serde_json::from_str(t.as_str()).unwrap();
            let data = &event["data"];
            match event["type"].as_str().unwrap() {
                "computer.safety.started" => safety += 1,
                "confirm.request" => {
                    send(
                        &mut c.ws,
                        "confirm.reply",
                        json!({"confirm_id": data["confirm_id"], "approved": true}),
                    )
                    .await
                }
                "computer.commands" => {
                    let item = data["cmds"][0].clone();
                    sent.push(item.clone());
                    ack(&mut c.ws, &item, true).await;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    let confirmed = work.await.unwrap();
    let lines: Vec<(&str, &str)> = sent
        .iter()
        .map(|i| (i["line"].as_str().unwrap(), i["mode"].as_str().unwrap()))
        .collect();
    assert_eq!(lines, [("move 50 40", "background"), ("click 100 80", "background")]);
    // Pixels, never a grid rewrite.
    assert_eq!(
        (&sent[1]["target"]["x"], &sent[1]["target"]["y"]),
        (&json!(100), &json!(80))
    );
    // One gate per pointer line; the point line itself is never sent.
    assert_eq!(safety, 2);
    // Live mode: no stop after the press.
    assert_eq!(
        *pointer.calls.lock().unwrap(),
        [("Click the Search button".to_string(), false)]
    );
    assert!(
        confirmed
            .last()
            .unwrap()
            .starts_with("point \"Click the Search button\" (pointer done"),
        "{confirmed:?}"
    );
}

#[tokio::test]
async fn only_a_private_target_app_client_gets_the_pointer_lane() {
    let cfg = Config {
        pointer: "dexter:ws://127.0.0.1:8770/ws".into(),
        ..config()
    };
    let session = |create: Value| {
        let s = standalone(cfg.clone());
        let mut d = json!({"modes": ["dry-run", "guide"]});
        d.as_object_mut().unwrap().extend(create.as_object().unwrap().clone());
        s.create(d.as_object().unwrap()).unwrap();
        s
    };
    let has = |s: &Arc<Session>| s.brain(false).unwrap().pointer.is_some();
    assert!(!has(&session(json!({}))), "no target app");
    assert!(
        !has(&session(json!({"target_app": "FixtureApp", "capture": "screen"}))),
        "whole screen"
    );
    assert!(has(&session(json!({"target_app": "FixtureApp", "capture": "app"}))));
    assert!(
        has(&session(json!({"target_app": "FixtureApp"}))),
        "older clients capture their app"
    );
    assert!(
        !has(&session(json!({"target_app": "FixtureApp", "mode": "guide"}))),
        "never in Guide"
    );
    let off = standalone(config());
    off.create(
        json!({"modes": ["dry-run"], "target_app": "FixtureApp"})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    assert!(!has(&off), "off by default");
    let bad = Config {
        pointer: "dexter:ws://10.0.0.5:8765/ws".into(),
        ..config()
    };
    let s = standalone(bad);
    s.create(
        json!({"modes": ["dry-run"], "target_app": "FixtureApp"})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    let Err(e) = s.brain(false) else {
        panic!("a cleartext remote pointer must not build")
    };
    assert!(format!("{e:?}").contains("unencrypted"), "{e:?}");
}

/// 0.1 s of a loud square wave (24 kHz PCM16) as one AUDIO_IN message.
fn speech(seq: u32) -> Message {
    let pcm = b"\x00\x10\x00\xf0".repeat(1_200);
    Message::binary(pack_media(MediaHeader { kind: 2, ts: 0.0, seq }, &pcm))
}

fn voice_client(stt: &str, env: &[(&str, &str)], provider: Option<ProviderFactory>) -> Arc<ServerConfig> {
    let cfg = Config {
        stt: stt.into(),
        ..config()
    };
    server_config(cfg, env, provider)
}

#[tokio::test]
async fn push_to_talk_starts_the_spoken_task() {
    let mut c = client("dry-run", json!({}), scripted(&["done \"ok\"\n"])).await;
    c.ws.send(speech(1)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({"pointer": {"x": 3, "y": 4}})).await;
    until(&mut c.ws, "task.updated", json!({"title": "search", "origin": "user"})).await;
}

#[tokio::test]
async fn silence_is_never_transcribed() {
    let mut c = client("dry-run", json!({}), None).await;
    let pcm = vec![0u8; 4_800];
    let msg = pack_media(
        MediaHeader {
            kind: 2,
            ts: 0.0,
            seq: 1,
        },
        &pcm,
    );
    c.ws.send(Message::binary(msg)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    let e = until(&mut c.ws, "error", json!({"code": "audio"})).await;
    assert_eq!(e["message"], "No speech heard");
}

#[tokio::test]
async fn a_spoken_stop_word_stops() {
    let cfg = voice_client("fake:stop", &[], None);
    let mut c = client_with(cfg, "dry-run", json!({})).await;
    send(&mut c.ws, "input.text.append", json!({"text": "test"})).await;
    command(&mut c.ws).await;
    c.ws.send(speech(1)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    until(&mut c.ws, "computer.label.updated", json!({"label": "Paused"})).await;
    until(&mut c.ws, "task.updated", json!({"state": "stopped"})).await;
    assert!(!c.s.busy());
}

#[tokio::test]
async fn missing_speech_key_names_the_configured_vendor() {
    for (stt, label) in [
        ("openai:gpt-4o-mini-transcribe", "OpenAI"),
        ("groq:whisper-large-v3-turbo", "Groq"),
        ("gemini:gemini-3.5-flash-lite", "Gemini"),
        ("deepseek:asr", "DeepSeek"),
    ] {
        let mut c = client_with(voice_client(stt, &[], None), "dry-run", json!({})).await;
        c.ws.send(speech(1)).await.unwrap();
        send(&mut c.ws, "input.audio.end", json!({})).await;
        let e = until(&mut c.ws, "error", json!({"code": "audio"})).await;
        let m = e["message"].as_str().unwrap();
        assert!(
            m.starts_with(&format!("No key for {label} speech to text.")) && m.ends_with("You can still type."),
            "{m}"
        );
    }
}

#[tokio::test]
async fn a_spoken_task_without_a_model_key_says_missing_key() {
    let cfg = Config {
        provider: "openai:gpt-5.2".into(),
        ..config()
    };
    let mut c = client_with(server_config(cfg, &[], None), "dry-run", json!({})).await;
    c.ws.send(speech(1)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    let e = until(&mut c.ws, "error", json!({"code": "missing_key"})).await;
    assert!(e["message"].as_str().unwrap().starts_with("No key for OpenAI."), "{e}");
}

/// A local Whisper server that answers every transcription with `text`,
/// or never answers when `text` is None.
async fn whisper(text: Option<&'static str>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let Some(text) = text else {
                held.push(sock);
                continue;
            };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..split]).to_ascii_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        break;
                    }
                }
                let body = json!({ "text": text }).to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn a_local_whisper_server_transcribes_with_no_key() {
    let base = whisper(Some(" [BLANK_AUDIO] search ")).await;
    let env = [("FREEFALL_WHISPER_LOCAL_BASE_URL", base.as_str())];
    let cfg = voice_client("whisper-local", &env, scripted(&["done \"ok\"\n"]));
    let mut c = client_with(cfg, "dry-run", json!({})).await;
    c.ws.send(speech(1)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    until(&mut c.ws, "task.updated", json!({"title": "search"})).await;
}

#[tokio::test]
async fn a_second_utterance_while_transcribing_is_busy_and_a_stop_cancels() {
    let base = whisper(None).await;
    let env = [("FREEFALL_WHISPER_LOCAL_BASE_URL", base.as_str())];
    let mut c = client_with(voice_client("whisper-local", &env, None), "dry-run", json!({})).await;
    c.ws.send(speech(1)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    c.ws.send(speech(2)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    let e = until(&mut c.ws, "error", json!({"code": "audio_busy"})).await;
    assert_eq!(e["message"], "Still transcribing, try again");
    send(
        &mut c.ws,
        "computer.input.nack",
        json!({"scope": "user-input", "cmd_ids": []}),
    )
    .await;
    until(&mut c.ws, "computer.label.updated", json!({"label": "Paused"})).await;
    // The cancelled utterance left nothing behind: the next one is heard.
    c.ws.send(speech(3)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    c.ws.send(speech(4)).await.unwrap();
    send(&mut c.ws, "input.audio.end", json!({})).await;
    until(&mut c.ws, "error", json!({"code": "audio_busy"})).await;
}

/// A planner that keeps every request it gets.
fn recording(calls: Arc<std::sync::Mutex<Vec<rustfall_llm::Request>>>) -> Option<ProviderFactory> {
    Some(Box::new(move || {
        let mut p = FakeProvider::scripted(vec!["done \"ok\"\n".into()], 50, Duration::ZERO);
        p.calls = calls.clone();
        Box::new(p)
    }))
}

/// The user message of the first planner request after `text` was typed.
async fn context_for(create: Value, state: Option<Value>, app_notes: bool, data: &std::path::Path) -> String {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cfg = Config {
        data_dir: data.to_string_lossy().into_owned(),
        app_notes,
        ..config()
    };
    let mut c = client_with(server_config(cfg, &[], recording(calls.clone())), "dry-run", create).await;
    if let Some(state) = state {
        send(&mut c.ws, "client.state", state).await;
    }
    send(&mut c.ws, "input.text.append", json!({"text": "reply to Ana"})).await;
    let done = command(&mut c.ws).await;
    ack(&mut c.ws, &done, true).await;
    until(&mut c.ws, "task.updated", json!({"state": "done"})).await;
    let req = calls.lock().unwrap()[0].clone();
    req.messages.last().unwrap().content.clone()
}

#[tokio::test]
async fn app_notes_reach_the_planner_only_in_their_app() {
    let dir = tempfile::tempdir().unwrap();
    let store = rustfall_brain::app_notes::AppNotes::in_data_dir(dir.path());
    store.add("Mail", "Sign emails with 'Best, Sam'").unwrap();
    store.add("Notes", "Use bullet points").unwrap();
    let mine = "- Sign emails with 'Best, Sam'";
    // The target app's notes, never another app's.
    let ctx = context_for(json!({"target_app": "mail.app"}), None, true, dir.path()).await;
    assert!(
        ctx.contains("The user's notes for Mail (their preferences") && ctx.contains(mine),
        "{ctx}"
    );
    assert!(!ctx.contains("bullet"), "{ctx}");
    // Without a target app: the app the client reports in front.
    let front = json!({"frontmost_app": "Notes"});
    let ctx = context_for(json!({}), Some(front.clone()), true, dir.path()).await;
    assert!(ctx.contains("- Use bullet points") && !ctx.contains(mine), "{ctx}");
    // Off in the config, or for this session.
    let ctx = context_for(json!({}), Some(front.clone()), false, dir.path()).await;
    assert!(!ctx.contains("notes for"), "{ctx}");
    let ctx = context_for(json!({"app_notes": false}), Some(front), true, dir.path()).await;
    assert!(!ctx.contains("notes for"), "{ctx}");
    // No app known: no notes.
    let ctx = context_for(json!({}), None, true, dir.path()).await;
    assert!(!ctx.contains("notes for"), "{ctx}");
}

#[tokio::test]
async fn mcp_tools_reach_the_session() {
    use rustfall_mcp::{ControlBridge, call_tool};
    let mut c = client("dry-run", json!({}), None).await;
    let path = scratch("mcp");
    let _ctl = rustfall_server::control::start_tcp(c._hub.clone(), path.clone())
        .await
        .unwrap();
    let bridge = ControlBridge { path, port: 8765 };
    let args = |v: Value| v.as_object().unwrap().clone();
    let tasks = call_tool(&bridge, "freefall_tasks", &args(json!({}))).await;
    assert_eq!(
        tasks,
        json!({"content": [], "structuredContent": {"result": []}, "isError": false})
    );
    let seen = call_tool(&bridge, "freefall_observe", &args(json!({}))).await;
    assert_eq!(seen["content"][1]["mimeType"], "image/jpeg");
    assert!(
        seen["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("{\"seq\": 17, "),
        "{seen}"
    );
    let mode = call_tool(&bridge, "freefall_set_mode", &args(json!({"mode": "drive"}))).await;
    assert_eq!(mode["isError"], true, "{mode}");
    let b = bridge;
    let act = tokio::spawn(async move { call_tool(&b, "freefall_act", &args(json!({"lines": ["click 4 6"]}))).await });
    let cmd = command(&mut c.ws).await;
    ack(&mut c.ws, &cmd, true).await;
    let done = act.await.unwrap();
    assert_eq!(done["structuredContent"]["result"], json!(["click 4 6 (ok)"]), "{done}");
}

/// The ChatGPT plan's Codex app-server starts when the session opens, before
/// any task (test_provider_warm.py), with tests/codex_stub.py as Codex.
#[cfg(unix)]
#[tokio::test]
async fn the_codex_app_server_starts_when_the_session_opens() {
    use std::os::unix::fs::PermissionsExt;
    let Some(py) = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|d| std::path::Path::new(d).join("python3"))
        .find(|p| p.is_file())
    else {
        eprintln!("skipped: no python3 on PATH");
        return;
    };
    let stub = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/codex_stub.py")
        .canonicalize()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let exe = home.join("bin/codex");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    let log = home.join("codex.jsonl");
    let settings = home.join("settings.json");
    std::fs::write(&settings, json!({"CODEX_STUB_LOG": log.to_string_lossy()}).to_string()).unwrap();
    std::fs::write(
        &exe,
        format!(
            "#!{}\nimport json, os, runpy\nos.environ.update(json.load(open({:?}, encoding='utf-8')))\n\
             runpy.run_path({:?}, run_name='__main__')\n",
            py.display(),
            settings.display().to_string(),
            stub.display().to_string()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = Config {
        provider: "chatgpt:".into(),
        codex_bin: exe.to_string_lossy().into_owned(),
        data_dir: home.join("data").to_string_lossy().into_owned(),
        ..config()
    };
    let home_s = home.to_string_lossy().into_owned();
    let scfg = server_config(cfg, &[("HOME", &home_s), ("PATH", "/usr/bin:/bin")], None);
    let (_hub, addr) = listen(scfg).await;
    let mut ws = connect(addr).await;
    send(
        &mut ws,
        "session.create",
        json!({"mode": "dry-run", "modes": ["dry-run"]}),
    )
    .await;
    until(&mut ws, "session.created", json!({"provider": "chatgpt:"})).await;
    let entries = || -> Vec<Value> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    let ready = async {
        loop {
            // The app-server answered account/read: it is up and signed in.
            if entries().iter().any(|e| e["in"]["method"] == "mcpServerStatus/list") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), ready).await.unwrap();
    // Nothing about the screen: no thread, no turn.
    assert!(!entries().iter().any(|e| e["in"]["method"] == "thread/start"));
    rustfall_llm::chatgpt::client::close_all().await;
}

#[tokio::test]
async fn log_sessions_writes_a_run_log_that_replay_reads() {
    let runs = tempfile::tempdir().unwrap();
    let cfg = Config {
        runs_dir: runs.path().to_string_lossy().into_owned(),
        log_sessions: true,
        ..config()
    };
    let provider = scripted(&["click 4 6\ndone \"ok\"\n"]);
    let mut c = client_with(server_config(cfg, &[], provider), "dry-run", json!({})).await;
    send(&mut c.ws, "input.text.append", json!({"text": "search"})).await;
    let cmd = command(&mut c.ws).await;
    ack(&mut c.ws, &cmd, true).await;
    let done = command(&mut c.ws).await;
    ack(&mut c.ws, &done, true).await;
    until(&mut c.ws, "task.updated", json!({"state": "done"})).await;
    c.s.close().await;
    let path = runs.path().join(format!("{}.jsonl", c.s.id));
    let (events, err) = rustfall_brain::telemetry::read_run(&std::fs::read(&path).unwrap());
    assert_eq!(err, None);
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types[0], "task_start", "{types:?}");
    assert_eq!(events[0]["mode"], "dry-run");
    for t in ["turn", "turn_done", "timing", "run_done"] {
        assert!(types.contains(&t), "{t} in {types:?}");
    }
}
