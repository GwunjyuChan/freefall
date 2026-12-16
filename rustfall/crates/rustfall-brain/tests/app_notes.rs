//! The per-app notes store against the Python one
//! (rustfall/scripts/gen_app_notes_fixtures.py).

use rustfall_brain::app_notes::{AppNotes, Notes, app_key, shown_name_hint};
use rustfall_brain::prompt::plain_note;
use serde_json::{Map, Value, json};

fn fixtures() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/app_notes.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn notes_json(n: &Notes) -> Value {
    let m: Map<String, Value> = n.iter().map(|(a, l)| (a.clone(), json!(l))).collect();
    Value::Object(m)
}

#[test]
fn keys_hints_and_plain_notes_match() {
    let f = fixtures();
    for c in f["keys"].as_array().unwrap() {
        assert_eq!(app_key(s(&c["name"])), s(&c["key"]), "{c}");
    }
    for c in f["hints"].as_array().unwrap() {
        let running: Vec<(String, String)> = c["running"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (s(&p[0]).to_string(), s(&p[1]).to_string()))
            .collect();
        assert_eq!(
            shown_name_hint(s(&c["app"]), &running)
                .map(Value::from)
                .unwrap_or(Value::Null),
            c["hint"],
            "{c}"
        );
    }
    for c in f["plain"].as_array().unwrap() {
        assert_eq!(plain_note(s(&c["text"])), s(&c["plain"]), "{c}");
    }
}

#[test]
fn store_operations_match() {
    let dir = tempfile::tempdir().unwrap();
    let store = AppNotes::new(dir.path().join("app-notes.json"));
    for c in fixtures()["ops"].as_array().unwrap() {
        let op = c["op"].as_array().unwrap();
        let arg = |i: usize| op.get(i).and_then(Value::as_str);
        let got = match s(&op[0]) {
            "all" => store.all().map(|n| notes_json(&n)),
            "add" => store.add(arg(1).unwrap(), arg(2).unwrap()).map(|(a, l)| json!([a, l])),
            "for_app" => Ok(store.for_app(arg(1)).map_or(Value::Null, |(a, l)| json!([a, l]))),
            "remove" => store.remove(arg(1).unwrap()).map(|a| json!(a)),
            "clear" => store.clear().map(|()| Value::Null),
            other => panic!("{other}"),
        };
        match got {
            Ok(v) => {
                assert_eq!(v, c["value"], "{c}");
                let file = std::fs::read_to_string(&store.path).ok();
                assert_eq!(file.map(Value::from).unwrap_or(Value::Null), c["file"], "{c}");
            }
            Err(e) => assert_eq!(e.0, s(&c["error"]), "{c}"),
        }
    }
}

#[test]
fn hand_edited_files_read_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let store = AppNotes::new(dir.path().join("app-notes.json"));
    for c in fixtures()["raw"].as_array().unwrap() {
        std::fs::write(&store.path, s(&c["raw"])).unwrap();
        match store.all() {
            Ok(n) => assert_eq!(notes_json(&n), c["value"], "{c}"),
            Err(e) => {
                assert_eq!(c["error"], true, "{c}: {e}");
                assert!(e.0.starts_with("cannot read "), "{e}");
                // A broken file means no notes, not a failed task.
                assert_eq!(store.for_app(Some("Mail")), None);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn the_store_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = AppNotes::in_data_dir(&data);
    store.add("Mail", "hi").unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&store.path), 0o600);
    // No temp file is left behind.
    let names: Vec<String> = std::fs::read_dir(&data)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}"); // the notes and their lock file
}

#[test]
fn writers_wait_for_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app-notes.json");
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                AppNotes::new(path).add("Mail", &format!("note {}", i % 5)).ok();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let (_, lines) = AppNotes::new(path).for_app(Some("mail")).unwrap();
    let mut lines = lines.clone();
    lines.sort();
    assert_eq!(lines, ["note 0", "note 1", "note 2", "note 3", "note 4"]);
}
