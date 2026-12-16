//! The input planner and display mapping must match the Python brain
//! (fixtures from scripts/gen_act_fixtures.py).

use std::sync::Arc;

use rustfall_brain::act::events::{HeldState, OSEvent, plan_events};
use rustfall_brain::act::mapping::Mapping;
use rustfall_brain::commands::Command;
use rustfall_brain::screen::{DisplayGeometry, ScreenFrame};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/act.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn frame(w: u32, h: u32, display: &Value) -> ScreenFrame {
    let image = rustfall_llm::Frame {
        jpeg: Arc::new(vec![]),
        width: w,
        height: h,
    };
    let mut f = ScreenFrame::new(image, 0.0);
    if let Some(d) = display.as_array() {
        let n = |i: usize| d[i].as_f64().unwrap();
        f.display = Some(DisplayGeometry::new(
            d[0].as_i64().unwrap(),
            n(1),
            n(2),
            n(3),
            n(4),
            n(5),
        ));
    }
    f
}

fn event(e: &OSEvent) -> Value {
    json!([
        e.kind.as_str(),
        e.x,
        e.y,
        e.button,
        e.click_state,
        e.keycode,
        e.key,
        e.flags,
        e.text,
        e.dx,
        e.dy,
        e.ms,
        e.describe()
    ])
}

fn held(v: &Value) -> HeldState {
    HeldState {
        keys: v[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_string())
            .collect(),
        button: v[1].as_str().map(str::to_string),
    }
}

#[test]
fn events_match_python() {
    let data = fixtures();
    let cases = data["cases"].as_array().unwrap();
    let mut bad = vec![];
    for c in cases {
        let cmd = Command::new(
            c["cmd"]["verb"].as_str().unwrap(),
            c["cmd"]["args"].as_object().unwrap().clone(),
            c["cmd"]["verb"].as_str().unwrap(),
            0,
        );
        let mapping = c["mapped"]
            .as_bool()
            .unwrap()
            .then(|| Mapping::for_frame(&frame(1280, 800, &c["display"])));
        let mut h = held(&c["held"]);
        let got = match plan_events(&cmd, mapping.as_ref(), &mut h) {
            Ok(evs) => json!({"events": evs.iter().map(event).collect::<Vec<_>>(), "error": null}),
            Err(e) => {
                let kind = if e.starts_with("unknown key") {
                    "KeyError"
                } else {
                    "ValueError"
                };
                json!({"events": null, "error": kind})
            }
        };
        let got = json!({
            "events": got["events"], "error": got["error"],
            "held_after": [h.keys, h.button], "held_describe": h.describe(), "held_flags": h.flags(),
        });
        let want = json!({
            "events": c["events"], "error": c["error"], "held_after": c["held_after"],
            "held_describe": c["held_describe"], "held_flags": c["held_flags"],
        });
        if got != want {
            bad.push(format!("{}\n  want {want}\n  got  {got}", c["cmd"]));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} differ:\n{}",
        bad.len(),
        cases.len(),
        bad[..bad.len().min(5)].join("\n")
    );
}

#[test]
fn mapping_matches_python() {
    let data = fixtures();
    let points = data["points"].as_array().unwrap();
    let mut bad = vec![];
    for p in points {
        let (w, h) = (
            p["size"][0].as_u64().unwrap() as u32,
            p["size"][1].as_u64().unwrap() as u32,
        );
        let m = Mapping::for_frame(&frame(w, h, &p["display"]));
        let (x, y) = (p["xy"][0].as_f64().unwrap(), p["xy"][1].as_f64().unwrap());
        let (gx, gy) = (p["gxy"][0].as_f64().unwrap(), p["gxy"][1].as_f64().unwrap());
        let g = m.to_global(x, y);
        let got = json!({"global": [g.0, g.1], "shot": m.to_shot(gx, gy), "back": m.to_shot(g.0, g.1)});
        let want = json!({"global": p["global"], "shot": p["shot"], "back": p["back"]});
        if got != want {
            bad.push(format!("{p}\n  got {got}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} differ:\n{}",
        bad.len(),
        points.len(),
        bad[..bad.len().min(5)].join("\n")
    );
}
