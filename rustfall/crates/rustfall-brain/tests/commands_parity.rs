//! The Rust line parser against the Python one, line for line.
//! Fixtures: `scripts/gen_command_fixtures.py` (make rustfall-fixtures).

use std::collections::BTreeMap;

use rustfall_brain::commands::keys::KeyHost;
use rustfall_brain::commands::{Bounds, CoordinateSpace, Elements, LineParser, Parsed, parse_line};
use serde_json::{Map, Value, json};

struct Table {
    rows: BTreeMap<i64, Map<String, Value>>,
    id: Value,
}

impl Elements for Table {
    fn get(&self, n: i64) -> Option<&Map<String, Value>> {
        self.rows.get(&n)
    }
    fn table(&self) -> Value {
        self.id.clone()
    }
}

fn fixtures() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/commands.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn table(data: &Value) -> Table {
    let rows = data["elements"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.parse().unwrap(), v.as_object().unwrap().clone()))
        .collect();
    Table {
        rows,
        id: data["table_id"].clone(),
    }
}

fn encode(p: Option<&Parsed>) -> Value {
    match p {
        None => Value::Null,
        Some(Parsed::Command(c)) => {
            json!({"verb": c.verb, "args": c.args, "raw": c.raw, "index": c.index, "source": c.source})
        }
        Some(Parsed::Rejected(r)) => json!({"rejected": r.reason, "raw": r.raw, "index": r.index}),
    }
}

fn size(v: &Value) -> Option<i64> {
    v.as_i64()
}

#[test]
fn every_line_parses_like_python() {
    let data = fixtures();
    let t = table(&data);
    let mut failures = Vec::new();
    let cases = data["lines"].as_array().unwrap();
    for c in cases {
        let line = c["line"].as_str().unwrap();
        let bounds = Bounds {
            width: size(&c["width"]),
            height: size(&c["height"]),
        };
        let elements: Option<&dyn Elements> = if c["table"].as_bool().unwrap() { Some(&t) } else { None };
        let host = KeyHost {
            windows: c["windows"].as_bool().unwrap(),
        };
        let index = c["index"].as_u64().unwrap() as usize;
        let got = encode(parse_line(line, bounds, index, elements, host).as_ref());
        if got != c["out"] {
            failures.push(format!("{line:?}\n  python: {}\n  rust:   {got}", c["out"]));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} lines differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn every_streamed_reply_parses_like_python() {
    let data = fixtures();
    let t = table(&data);
    let mut failures = Vec::new();
    let cases = data["replies"].as_array().unwrap();
    for c in cases {
        let text = c["text"].as_str().unwrap();
        let space = match c["space"].as_str().unwrap() {
            "norm1000" => CoordinateSpace::Norm1000,
            _ => CoordinateSpace::Pixels,
        };
        let elements: Option<&dyn Elements> = if c["table"].as_bool().unwrap() { Some(&t) } else { None };
        let host = KeyHost {
            windows: c["windows"].as_bool().unwrap(),
        };
        let mut p = LineParser::new(size(&c["width"]), size(&c["height"]), space, elements, host).unwrap();
        // Stream one character at a time: the result may not depend on chunking.
        let mut out = Vec::new();
        for ch in text.chars() {
            out.extend(p.feed(&ch.to_string()));
        }
        out.extend(p.flush());
        let got = Value::Array(out.iter().map(|x| encode(Some(x))).collect());
        let prose = json!(p.prose);
        if got != c["out"] || prose != c["prose"] {
            failures.push(format!(
                "{text:?}\n  python: {} {}\n  rust:   {got} {prose}",
                c["out"], c["prose"]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} replies differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}
