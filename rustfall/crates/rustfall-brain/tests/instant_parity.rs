//! Instant commands match and plan as the Python brain's (`instant.py`).
//! Fixtures: `PYTHONPATH=src python3 rustfall/scripts/gen_instant_fixtures.py`.

use rustfall_brain::commands::keys::KeyHost;
use rustfall_brain::instant::{Intent, match_text, plan};
use rustfall_brain::prompt::Platform;
use serde_json::{Value, json};

fn intent_json(i: &Intent) -> Value {
    json!({"kind": i.kind, "text": i.text, "keys": i.keys, "dx": i.dx, "dy": i.dy, "button": i.button,
           "count": i.count, "scale": i.scale, "pages": i.pages})
}

#[test]
fn instant_commands_match_python() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/instant.json")).unwrap();
    // The fixtures come from a brain on macOS or Linux, where Delete is backspace.
    let host = KeyHost { windows: false };
    for case in cases.as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        let platform = Platform::parse(case["platform"].as_str().unwrap()).unwrap();
        let last = case["last_scroll"]
            .as_array()
            .map(|a| (a[0].as_f64().unwrap(), a[1].as_i64().unwrap(), a[2].as_i64().unwrap()));
        let got = match_text(text, last, Some(100.0), platform, host);
        let want = &case["intent"];
        assert_eq!(got.as_ref().map(intent_json).unwrap_or(Value::Null), *want, "{case}");
        let Some(intent) = got else { continue };
        for p in case["plans"].as_array().unwrap() {
            let pointer = p["pointer"]
                .as_array()
                .map(|a| (a[0].as_i64().unwrap(), a[1].as_i64().unwrap()));
            let out = plan(&intent, p["w"].as_i64().unwrap(), p["h"].as_i64().unwrap(), pointer);
            match out {
                Ok(lines) => assert_eq!(json!(lines), p["lines"], "{text} {p}"),
                Err(e) => assert_eq!(json!(e.0), p["error"], "{text} {p}"),
            }
        }
    }
}
