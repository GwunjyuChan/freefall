//! The Dexter client against a fake dexter-server on a loopback port
//! (`tests/test_pointer.py`): the handshake, cropped frames, steps to
//! lines, dry-run, the frame guard, denied lines, the press limit.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use image::{Rgb, RgbImage};
use rmpv::Value;
use rustfall_brain::point::{LineFuture, PointResult, Pointer};
use rustfall_brain::screen::{FrameRing, ScreenFrame};
use rustfall_point::DexterPointer;
use rustfall_point::dexter::box_guard;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

const W: u32 = 400;
const H: u32 = 300;
/// The target app's window in frame px; black elsewhere.
const APP: (u32, u32, u32, u32) = (100, 80, 300, 220);

fn masked_jpeg(outside: bool) -> Vec<u8> {
    let mut im = RgbImage::new(W, H);
    for (x, y, p) in im.enumerate_pixels_mut() {
        if (APP.0..APP.2).contains(&x) && (APP.1..APP.3).contains(&y) {
            *p = Rgb([200, 200, 200]);
        } else if outside && x < 60 && y < 60 {
            *p = Rgb([255, 255, 255]);
        }
    }
    let mut out = Vec::new();
    im.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90))
        .unwrap();
    out
}

fn frame(jpeg: Vec<u8>, t: f64) -> ScreenFrame {
    ScreenFrame::new(
        rustfall_llm::Frame {
            jpeg: Arc::new(jpeg),
            width: W,
            height: H,
        },
        t,
    )
}

fn ring_with(jpeg: Vec<u8>) -> Arc<FrameRing> {
    let ring = Arc::new(FrameRing::new(8));
    ring.push(frame(jpeg, 0.0), Some(1));
    ring
}

fn s(v: &str) -> Value {
    Value::from(v)
}

fn map(kind: &str, fields: Vec<(&str, Value)>) -> Vec<u8> {
    let mut m = vec![(s("type"), s(kind))];
    m.extend(fields.into_iter().map(|(k, v)| (s(k), v)));
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, &Value::Map(m)).unwrap();
    out
}

fn get<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.as_map()
        .unwrap()
        .iter()
        .find(|(key, _)| key.as_str() == Some(k))
        .map(|(_, v)| v)
        .unwrap_or(&Value::Nil)
}

type Step = (Vec<[f64; 5]>, Option<&'static str>);

fn rows(x: f64, y: f64, left: [u8; 4]) -> Vec<[f64; 5]> {
    left.iter().map(|&l| [x, y, f64::from(l), 0.0, 0.0]).collect()
}

#[derive(Default)]
struct Seen {
    /// (type, the message without its frame)
    msgs: Vec<(String, Value)>,
    obs_sizes: Vec<(u32, u32)>,
}

/// Speaks protocol 106. Answers each requested obs with the next scripted step.
async fn fake_dexter(steps: Vec<Step>) -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut steps = steps.into_iter();
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Binary(data) = msg else { continue };
            let raw = rmpv::decode::read_value(&mut &data[..]).unwrap();
            let kind = get(&raw, "type").as_str().unwrap().to_string();
            let mut rest = raw.clone();
            if let Value::Map(m) = &mut rest {
                m.retain(|(k, _)| k.as_str() != Some("frame"));
            }
            if let Some(jpeg) = get(&raw, "frame").as_slice() {
                let img = image::load_from_memory(jpeg).unwrap();
                log.lock().unwrap().obs_sizes.push((img.width(), img.height()));
            }
            log.lock().unwrap().msgs.push((kind.clone(), rest));
            let sid = || get(&raw, "session_id").clone();
            let reply = match kind.as_str() {
                "config" => Some(map(
                    "server_config",
                    vec![
                        ("protocol_version", Value::from(106)),
                        ("control_hz", Value::from(30)),
                        (
                            "image_schedule",
                            Value::Map(vec![
                                (s("request_stride"), Value::from(4)),
                                (s("images_per_request"), Value::from(1)),
                                (s("image_stride"), Value::from(1)),
                                (s("image_on_every_capture"), Value::from(true)),
                            ]),
                        ),
                        (
                            "play",
                            Value::Map(vec![
                                (s("button_threshold"), Value::F64(0.5)),
                                (s("cursor_deadzone"), Value::F64(0.0)),
                                (s("scroll_threshold"), Value::F64(0.5)),
                                (s("scroll_gain"), Value::F64(1.0)),
                            ]),
                        ),
                        ("combine", Value::Map(vec![(s("name"), s("play_steps"))])),
                        ("model", s("dexter-1-0.8b")),
                    ],
                )),
                "view" => Some(map(
                    "view_set",
                    vec![(
                        "capture",
                        Value::Map(vec![
                            (s("x"), Value::from(50)),
                            (s("y"), Value::from(40)),
                            (s("w"), Value::from(300)),
                            (s("h"), Value::from(220)),
                        ]),
                    )],
                )),
                "warmup" => Some(map("warmup_done", vec![])),
                "session_begin" => Some(map("session_ready", vec![("session_id", sid())])),
                "session_end" => Some(map("session_ended", vec![("session_id", sid())])),
                "obs" => {
                    let fid = get(&raw, "frame_id").as_i64().unwrap();
                    ws.send(Message::Binary(
                        map("obs_ack", vec![("session_id", sid()), ("frame_id", Value::from(fid))]).into(),
                    ))
                    .await
                    .unwrap();
                    if get(&raw, "request").as_bool() == Some(true) {
                        steps.next().map(|(step_rows, status)| {
                            let mut fields = vec![
                                ("session_id", sid()),
                                (
                                    "rows",
                                    Value::Array(
                                        step_rows
                                            .iter()
                                            .map(|r| Value::Array(r.iter().map(|v| Value::F64(*v)).collect()))
                                            .collect(),
                                    ),
                                ),
                                ("first_frame_id", Value::from(fid + 2)),
                                ("read_frame_id", Value::from(fid)),
                                ("inference_ms", Value::F64(12.5)),
                            ];
                            if let Some(st) = status {
                                fields.push(("step_status", s(st)));
                            }
                            map("actions", fields)
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(r) = reply
                && ws.send(Message::Binary(r.into())).await.is_err()
            {
                return;
            }
        }
    });
    (url, seen)
}

struct Run {
    result: PointResult,
    lines: Vec<String>,
    seen: Arc<Mutex<Seen>>,
}

async fn run_pointer(steps: Vec<Step>, guard: bool, jpeg: Vec<u8>, ok: bool, stop_after_press: bool) -> Run {
    let (url, seen) = fake_dexter(steps).await;
    let mut p = DexterPointer::new(&url, None).unwrap();
    p.max_seconds = 3.0;
    if guard {
        p.guard = Some(box_guard((100, 80, 300, 220)));
    }
    let ring = ring_with(jpeg);
    let lines = Mutex::new(Vec::new());
    let dispatch = |line: String| -> LineFuture<'_> {
        let lines = &lines;
        Box::pin(async move {
            lines.lock().unwrap().push(line);
            ok
        })
    };
    let stop = || false;
    let result = p
        .point(
            "Click the \"Search\" button",
            ring.as_ref(),
            &dispatch,
            &stop,
            stop_after_press,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    Run {
        result,
        lines: lines.into_inner().unwrap(),
        seen,
    }
}

#[tokio::test]
async fn the_pointer_streams_the_cropped_capture_and_maps_steps_to_lines() {
    let steps = vec![
        (rows(0.5, 0.5, [0; 4]), None),       // move toward the button
        (rows(0.5, 0.5, [1, 0, 0, 0]), None), // click it
        (rows(0.5, 0.5, [0; 4]), Some("complete")),
    ];
    let r = run_pointer(steps, false, masked_jpeg(false), true, false).await;
    assert_eq!(r.result.status, "done", "{:?}", r.result);
    assert_eq!(r.lines, ["click 200 150"]); // the move is under 3 px from the start point
    assert_eq!(r.result.steps, 3);
    assert_eq!(r.result.step_ms.len(), 3);
    assert_eq!(r.result.inference_ms, [12.5; 3]);
    let seen = r.seen.lock().unwrap();
    let kinds: Vec<&str> = seen.msgs.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds[..5], ["config", "view", "warmup", "session_begin", "instruction"]);
    assert_eq!(kinds.last(), Some(&"session_end"));
    let view = &seen.msgs[1].1;
    let r_of = |v: &Value, k: &str| get(v, k).as_i64().unwrap();
    let display = get(view, "display");
    assert_eq!(
        (
            r_of(display, "x"),
            r_of(display, "y"),
            r_of(display, "w"),
            r_of(display, "h")
        ),
        (0, 0, 400, 300)
    );
    // The view asks for the lit (unmasked) app region only.
    let wanted = get(view, "wanted");
    assert!(
        (r_of(wanted, "x") - 100).abs() <= 2 && (r_of(wanted, "w") - 200).abs() <= 3,
        "{wanted}"
    );
    assert!(seen.obs_sizes.iter().all(|&s| s == (300, 220)), "{:?}", seen.obs_sizes);
    let instruction = &seen.msgs[4].1;
    assert_eq!(get(instruction, "text").as_str(), Some("Click the \"Search\" button"));
    let obs: Vec<&Value> = seen.msgs.iter().filter(|(k, _)| k == "obs").map(|(_, v)| v).collect();
    assert!(obs.iter().all(|o| get(o, "state").as_array().unwrap().len() == 5));
    let ids: Vec<i64> = obs.iter().map(|o| get(o, "frame_id").as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
}

#[tokio::test]
async fn dry_run_stops_after_the_first_press() {
    let mut steps = vec![(rows(0.2, 0.2, [0; 4]), None), (rows(0.2, 0.2, [1, 0, 1, 0]), None)];
    steps.extend((0..20).map(|_| (rows(0.2, 0.2, [0; 4]), None)));
    let r = run_pointer(steps, false, masked_jpeg(false), true, true).await;
    assert_eq!(r.result.status, "pressed", "{:?}", r.result);
    assert_eq!(r.lines, ["move 110 84", "double 110 84"]);
    assert!(r.result.first_press_ms.is_some());
}

#[tokio::test]
async fn the_frame_guard_refuses_before_anything_is_sent() {
    let steps = || vec![(rows(0.5, 0.5, [0; 4]), Some("complete"))];
    let r = run_pointer(steps(), true, masked_jpeg(true), true, false).await;
    assert_eq!(r.result.status, "error");
    assert!(r.result.detail.contains("frame guard"), "{}", r.result.detail);
    assert!(r.seen.lock().unwrap().msgs.is_empty() && r.lines.is_empty());
    let ok = run_pointer(steps(), true, masked_jpeg(false), true, false).await;
    assert_eq!(ok.result.status, "done", "{:?}", ok.result);
    assert!(!ok.seen.lock().unwrap().obs_sizes.is_empty());
}

#[tokio::test]
async fn a_guard_failure_mid_run_has_its_own_error_and_drops_queued_lines() {
    let (url, _seen) = fake_dexter({
        let mut s = vec![
            (rows(0.3, 0.3, [1, 0, 0, 0]), None),
            (rows(0.6, 0.6, [1, 0, 0, 0]), None),
        ];
        s.extend((0..30).map(|_| (rows(0.6, 0.6, [0; 4]), None)));
        s
    })
    .await;
    let mut p = DexterPointer::new(&url, None).unwrap();
    p.max_seconds = 3.0;
    p.guard = Some(box_guard((100, 80, 300, 220)));
    let ring = ring_with(masked_jpeg(false));
    let lines = Mutex::new(Vec::new());
    let dispatch = |line: String| -> LineFuture<'_> {
        let (lines, ring) = (&lines, &ring);
        Box::pin(async move {
            let n = {
                let mut l = lines.lock().unwrap();
                l.push(line);
                l.len()
            };
            if n == 1 {
                // The second click gets queued meanwhile.
                tokio::time::sleep(Duration::from_millis(400)).await;
                ring.push(frame(masked_jpeg(true), 1.0), Some(2));
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            true
        })
    };
    let stop = || false;
    let result = p.point("Click OK", ring.as_ref(), &dispatch, &stop, false).await;
    assert_eq!(result.status, "error", "{result:?}");
    assert!(
        result.detail.starts_with("frame guard refused a frame mid-run"),
        "{}",
        result.detail
    );
    assert_eq!(lines.into_inner().unwrap(), ["click 140 106"]); // the queued second click was dropped
}

#[tokio::test]
async fn a_denied_line_stops_the_pointer() {
    let mut steps = vec![(rows(0.3, 0.3, [1, 0, 0, 0]), None)];
    steps.extend((0..20).map(|_| (rows(0.3, 0.3, [0; 4]), None)));
    let r = run_pointer(steps, false, masked_jpeg(false), false, false).await;
    assert_eq!(r.result.status, "stopped", "{:?}", r.result);
    assert_eq!(r.lines, ["click 140 106"]);
}

#[tokio::test]
async fn repeated_presses_stop_at_the_limit() {
    // The app shows no effect (locked screen, slow app): Dexter keeps clicking.
    let steps = (0..20).map(|_| (rows(0.3, 0.3, [1, 0, 0, 0]), None)).collect();
    let r = run_pointer(steps, false, masked_jpeg(false), true, false).await;
    assert_eq!(r.result.status, "stopped", "{:?}", r.result);
    assert!(r.result.detail.contains("press limit"), "{}", r.result.detail);
    assert_eq!(r.lines, ["click 140 106", "click 140 106"]);
}

#[tokio::test]
async fn an_unreachable_server_is_an_error_not_a_crash() {
    // A port nobody listens on: bind one, then let it go.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let p = DexterPointer::new(&format!("ws://127.0.0.1:{port}/ws"), None).unwrap();
    let ring = ring_with(masked_jpeg(false));
    let dispatch = |_: String| -> LineFuture<'_> { Box::pin(async { true }) };
    let stop = || false;
    let result = p.point("Click OK", ring.as_ref(), &dispatch, &stop, false).await;
    assert_eq!(result.status, "error");
    assert!(result.detail.contains("cannot reach"), "{}", result.detail);
}

#[tokio::test]
async fn the_probe_handshake_sends_no_frames() {
    let (url, seen) = fake_dexter(vec![]).await;
    let p = DexterPointer::new(&url, None).unwrap();
    let line = p.probe(Duration::from_secs(3)).await.unwrap();
    assert!(line.starts_with("model dexter-1-0.8b, 30 Hz, handshake "), "{line}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let kinds: Vec<String> = seen.lock().unwrap().msgs.iter().map(|(k, _)| k.clone()).collect();
    assert_eq!(kinds, ["config"]);
}
