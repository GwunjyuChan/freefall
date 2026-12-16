//! Routines read, resolve and record as the Python brain's (`tasks/routines.py`).
//! Fixtures: `PYTHONPATH=src python3 rustfall/scripts/gen_routine_fixtures.py`.

use rustfall_brain::commands::keys::KeyHost;
use rustfall_brain::commands::{Bounds, Elements, Parsed, parse_line};
use rustfall_brain::elements::parse_table;
use rustfall_brain::routines::{Recording, Routine};
use serde_json::{Value, json};

const HOST: KeyHost = KeyHost { windows: false };

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/routines.json")).unwrap()
}

#[test]
fn routines_read_as_in_python() {
    for case in fixtures()["routines"].as_array().unwrap() {
        match Routine::read(&case["input"], &[]) {
            Ok(r) => assert_eq!(r.payload(), case["payload"], "{}", case["input"]),
            Err(e) => assert_eq!(json!(e), case["error"], "{}", case["input"]),
        }
    }
}

#[test]
fn steps_resolve_on_a_table_as_in_python() {
    let f = fixtures();
    let table = parse_table(f["table"].as_object().unwrap()).unwrap();
    for case in f["resolved"].as_array().unwrap() {
        let data = json!({"request": "search Jev", "target": "Mail", "steps": [case["step"]]});
        let r = Routine::read(&data, &[]).unwrap();
        let line = r.steps[0].resolve(&table, &r.request, HOST).map(|c| c.raw);
        assert_eq!(json!(line), case["line"], "{}", case["step"]);
    }
}

#[test]
fn recordings_keep_what_python_keeps() {
    let f = fixtures();
    let table = parse_table(f["table"].as_object().unwrap()).unwrap();
    let bounds = Bounds {
        width: Some(400),
        height: Some(300),
    };
    for case in f["recordings"].as_array().unwrap() {
        let mut rec = Recording::new(case["request"].as_str().unwrap(), "Mail");
        let hits = case["hits"].as_array().unwrap();
        for (line, hit) in case["lines"].as_array().unwrap().iter().zip(hits) {
            let Some(Parsed::Command(cmd)) = parse_line(line.as_str().unwrap(), bounds, 0, Some(&table), HOST) else {
                panic!("{line}")
            };
            rec.acknowledge(&cmd, hit.as_i64().and_then(|n| table.get(n)));
        }
        assert_eq!(json!(rec.eligible), case["eligible"], "{case}");
        let steps: Vec<Value> = rec.steps.iter().map(|s| s.payload()).collect();
        assert_eq!(json!(steps), case["steps"], "{case}");
        let cand = rec.candidate("done", &[]).map(|r| r.payload());
        assert_eq!(cand.unwrap_or(Value::Null), case["candidate"], "{case}");
    }
}
