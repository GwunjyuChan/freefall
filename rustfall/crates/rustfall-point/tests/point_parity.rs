//! The pointer lane against the Python one: wire bytes and decoding, gesture
//! reading and mapping, request pacing and the URL rules. Fixtures come from
//! `scripts/gen_point_fixtures.py`.

use rustfall_brain::point::Rect;
use rustfall_config::Config;
use rustfall_point::dexter::Steps;
use rustfall_point::gestures::{Gesture, Kind, Lane, classify, presses_twice};
use rustfall_point::wire::{self, Actions, Message, Row};
use rustfall_point::{check_url, cleartext_remote, guard_for, pointer_url};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/point.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn rect(r: Rect) -> Value {
    json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})
}

fn rows(v: &Value) -> Vec<Row> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let a: Vec<f64> = r.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
            [a[0], a[1], a[2], a[3], a[4]]
        })
        .collect()
}

#[test]
fn encoded_messages_are_byte_identical() {
    let f = fixtures();
    let ours: Vec<(&str, Vec<u8>)> = vec![
        ("config", wire::config("freefall-0.2.0")),
        (
            "view",
            wire::view(
                Rect {
                    x: 0,
                    y: 0,
                    w: 1280,
                    h: 800,
                },
                Rect {
                    x: -3,
                    y: 40,
                    w: 300,
                    h: 70000,
                },
            ),
        ),
        ("warmup", {
            let mut b = vec![0xff, 0xd8];
            for _ in 0..2 {
                b.extend(0..=255u8);
            }
            wire::warmup(&b)
        }),
        (
            "session_begin",
            wire::session("session_begin", "ff_0123456789abcdef0123").unwrap(),
        ),
        ("session_end", wire::session("session_end", "s-1").unwrap()),
        (
            "instruction",
            wire::instruction("s1", "Click the \"Search\" button é", 0).unwrap(),
        ),
        (
            "instruction_long",
            wire::instruction("s1", &"x".repeat(300), 70000).unwrap(),
        ),
        (
            "obs",
            wire::obs("s1", &[1u8; 40], &[0.5, 0.25, 1.0, 0.0, -1.5], 3, 0.1, true),
        ),
        (
            "obs_big",
            wire::obs(
                "s1",
                &[2u8; 300],
                &[1e-9, 1.0, 0.0, 0.0, 0.0],
                1 << 40,
                12345.678,
                false,
            ),
        ),
        ("keepalive", wire::keepalive()),
    ];
    let cases = f["encode"].as_array().unwrap();
    assert_eq!(cases.len(), ours.len());
    for (case, (name, bytes)) in cases.iter().zip(ours) {
        assert_eq!(case["name"], name);
        assert_eq!(case["hex"].as_str().unwrap(), hex(&bytes), "{name}");
    }
    assert!(wire::session("session_begin", "../x").is_err());
    assert!(wire::session("view", "s1").is_err());
    assert!(wire::instruction("s1", "  ", 0).is_err());
}

fn decoded(m: &Message) -> Value {
    match m {
        Message::ServerConfig(c) => json!({
            "control_hz": c.control_hz,
            "request_stride": c.request_stride,
            "images_per_request": c.images_per_request,
            "image_stride": c.image_stride,
            "image_on_every_capture": c.image_on_every_capture,
            "button_threshold": c.button_threshold,
            "cursor_deadzone": c.cursor_deadzone,
            "scroll_threshold": c.scroll_threshold,
            "scroll_gain": c.scroll_gain,
            "combine": c.combine,
            "model": c.model,
        }),
        Message::ViewSet(r) => rect(*r),
        Message::ViewRefused(s) | Message::SessionReady(s) | Message::SessionEnded(s) => json!(s),
        Message::WarmupDone | Message::Keepalive => Value::Null,
        Message::ObsAck(s, f) => json!([s, f]),
        Message::Actions(a) => json!({
            "session_id": a.session_id,
            "rows": a.rows,
            "first_frame_id": a.first_frame_id,
            "read_frame_id": a.read_frame_id,
            "inference_ms": a.inference_ms,
            "step_status": a.step_status,
        }),
    }
}

/// JSON numbers compare by value: Python writes 0.0 where Rust has 0.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn decoding_accepts_and_refuses_what_python_does() {
    let f = fixtures();
    let mut bad = Vec::new();
    for case in f["decode"].as_array().unwrap() {
        let data = unhex(case["hex"].as_str().unwrap());
        let got = match wire::decode(&data) {
            Ok(m) => json!({"kind": m.kind(), "value": decoded(&m)}),
            Err(e) => json!({"error": e.0}),
        };
        let mut want = case.clone();
        want.as_object_mut().unwrap().remove("hex");
        if !same(&got, &want) {
            bad.push(format!("{}\n  python: {want}\n  rust:   {got}", case["hex"]));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of the decode cases differ:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

fn kind(name: &str) -> Kind {
    match name {
        "move" => Kind::Move,
        "hold" => Kind::Hold,
        "release" => Kind::Release,
        "click" => Kind::Click,
        "double" => Kind::Double,
        "right" => Kind::Right,
        "scroll" => Kind::Scroll,
        other => panic!("unknown gesture {other}"),
    }
}

#[test]
fn gestures_read_the_same() {
    let f = fixtures();
    for case in f["classify"].as_array().unwrap() {
        let r = rows(&case["rows"]);
        let th: Vec<f64> = case["thresholds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let g = classify(&r, case["held"].as_bool().unwrap(), th[0], th[1], th[2]);
        let want = &case["gesture"];
        assert_eq!(g.kind, kind(want["kind"].as_str().unwrap()), "{case}");
        assert_eq!(
            (g.x, g.y),
            (want["x"].as_f64().unwrap(), want["y"].as_f64().unwrap()),
            "{case}"
        );
        assert_eq!(g.ticks, want["ticks"].as_i64().unwrap(), "{case}");
        assert_eq!(
            presses_twice(&r, 0.5),
            case["presses_twice"].as_bool().unwrap(),
            "{case}"
        );
    }
}

#[test]
fn lanes_send_the_same_lines() {
    let f = fixtures();
    for case in f["lanes"].as_array().unwrap() {
        let c = &case["capture"];
        let cap = Rect {
            x: c["x"].as_i64().unwrap(),
            y: c["y"].as_i64().unwrap(),
            w: c["w"].as_i64().unwrap(),
            h: c["h"].as_i64().unwrap(),
        };
        let cursor = case["cursor"]
            .as_array()
            .map(|a| (a[0].as_i64().unwrap(), a[1].as_i64().unwrap()));
        let mut lane = Lane::new(cap, cursor);
        for step in case["steps"].as_array().unwrap() {
            let g = Gesture {
                kind: kind(step["kind"].as_str().unwrap()),
                x: step["x"].as_f64().unwrap(),
                y: step["y"].as_f64().unwrap(),
                ticks: step["ticks"].as_i64().unwrap(),
            };
            assert_eq!(json!(lane.lines(g)), step["lines"], "{step} in {c}");
        }
        assert_eq!(json!(lane.sent), case["sent"]);
    }
}

#[test]
fn requests_are_paced_the_same() {
    let f = fixtures();
    for case in f["pacing"].as_array().unwrap() {
        let mut s = Steps::new(case["stride"].as_i64().unwrap());
        for op in case["ops"].as_array().unwrap() {
            let frame = op["frame"].as_i64().unwrap();
            match op["op"].as_str().unwrap() {
                "due" => assert_eq!(s.due(frame), op["out"].as_bool().unwrap(), "{op}"),
                "requested" => s.requested(frame),
                _ => s.take(
                    &Actions {
                        session_id: "s1".into(),
                        rows: rows(&op["rows"]),
                        first_frame_id: op["first"].as_i64().unwrap(),
                        read_frame_id: op["read"].as_i64().unwrap(),
                        inference_ms: 1.0,
                        step_status: None,
                    },
                    frame,
                ),
            }
            let st = &op["state"];
            assert_eq!(json!(s.last_request), st["last_request"], "{op}");
            assert_eq!(json!(s.awaiting), st["awaiting"], "{op}");
            assert_eq!(json!(s.request_after), st["request_after"], "{op}");
            assert_eq!(json!(s.steps_end), st["steps_end"], "{op}");
            assert_eq!(json!(s.rows.len()), st["rows"], "{op}");
            let last = s.rows.back().map(|(f, r)| json!([f, r]));
            assert!(same(&json!(last), &st["last_row"]), "{op}");
        }
    }
}

#[test]
fn url_rules_match() {
    let f = fixtures();
    for case in f["urls"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        match check_url(url) {
            Ok(u) => assert_eq!(json!(u), case["ok"], "{url:?}"),
            Err(e) => assert_eq!(json!(e), case["error"], "{url:?}"),
        }
        if let Some(c) = case["cleartext_remote"].as_bool() {
            assert_eq!(cleartext_remote(url), c, "{url:?}");
        }
    }
    for case in f["pointer_urls"].as_array().unwrap() {
        let cfg = Config {
            dexter_url: case["dexter_url"].as_str().unwrap().into(),
            dexter_allow_cleartext: case["allow"].as_bool().unwrap(),
            ..Config::default()
        };
        match pointer_url(case["spec"].as_str().unwrap(), &cfg) {
            Ok(u) => assert_eq!(json!(u), case["ok"], "{case}"),
            Err(e) => assert_eq!(json!(e), case["error"], "{case}"),
        }
    }
    for case in f["guards"].as_array().unwrap() {
        let cfg = Config {
            pointer_guard_box: case["box"].as_str().unwrap().into(),
            ..Config::default()
        };
        match guard_for(&cfg) {
            Ok(g) => assert_eq!(json!(g.is_some()), case["ok"], "{case}"),
            Err(e) => assert_eq!(json!(e), case["error"], "{case}"),
        }
    }
}
