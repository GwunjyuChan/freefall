//! The Rust deciders' requests and answer parsing against the Python ones.
//! Fixtures: `scripts/gen_decider_fixtures.py` (make rustfall-fixtures).

use std::sync::Arc;
use std::time::Instant;

use rustfall_brain::decide::remote::{
    JevDecider, NemotronDecider, decisions_body, systemone_answers, systemone_questions,
};
use rustfall_brain::decide::structured::{PROMPT, answers, payload, rows_of, unfence, validate};
use rustfall_brain::decide::{Answer, DecideInput, Kind, Question};
use rustfall_llm::Frame;
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/deciders.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn question(v: &Value) -> Question {
    Question {
        name: v["name"].as_str().unwrap().into(),
        kind: match v["kind"].as_str().unwrap() {
            "predicate" => Kind::Predicate,
            "choice" => Kind::Choice,
            _ => Kind::Score,
        },
        instructions: v["instructions"].as_str().unwrap().into(),
        options: serde_json::from_value(v["options"].clone()).unwrap(),
        levels: v["levels"].as_u64().map(|l| l as u32),
    }
}

fn questions(v: &Value) -> Vec<Question> {
    v.as_array().unwrap().iter().map(question).collect()
}

fn answer_json(a: &Answer) -> Value {
    json!({
        "name": a.name, "kind": a.kind, "probability": a.probability, "choice": a.choice,
        "probabilities": a.probabilities, "score": a.score, "confidence": a.confidence, "backend": a.backend,
    })
}

fn outcome(r: Result<Vec<Answer>, String>) -> Value {
    match r {
        Ok(a) => json!({"ok": a.iter().map(answer_json).collect::<Vec<_>>()}),
        Err(e) => json!({"error": e}),
    }
}

#[test]
fn validation_matches_python() {
    let data = fixtures();
    for c in data["validation"].as_array().unwrap() {
        let got = validate(&questions(&c["questions"])).err();
        assert_eq!(json!(got), c["error"], "{}", c["questions"]);
    }
}

#[test]
fn reply_parsing_matches_python() {
    let data = fixtures();
    let mut failures = Vec::new();
    let start = Instant::now();
    for c in data["structured"].as_array().unwrap() {
        let qs = questions(&c["questions"]);
        let raw = c["raw"].as_str().unwrap();
        let got = outcome(rows_of(&unfence(raw)).and_then(|rows| answers(&qs, &rows, "structured:x", start)));
        if got != c["out"] {
            failures.push(format!("{raw}\n  python {}\n  rust   {got}", c["out"]));
        }
    }
    for c in data["systemone"].as_array().unwrap() {
        let qs = questions(&c["questions"]);
        let got = outcome(systemone_answers(&qs, &c["reply"], "typesafe:x", start));
        if got != c["out"] {
            failures.push(format!("{}\n  python {}\n  rust   {got}", c["reply"], c["out"]));
        }
    }
    // Latency differs run to run; the fixture carries none.
    assert!(
        failures.is_empty(),
        "{} replies differ:\n{}",
        failures.len(),
        failures[..failures.len().min(20)].join("\n")
    );
}

#[test]
fn requests_match_python() {
    let data = fixtures();
    assert_eq!(PROMPT, data["prompt"].as_str().unwrap());
    let jpeg: Vec<u8> = serde_json::from_value(data["jpeg"].clone()).unwrap();
    let frame = Frame {
        jpeg: Arc::new(jpeg),
        width: 4,
        height: 4,
    };
    for c in data["bodies"].as_array().unwrap() {
        let qs = questions(&c["questions"]);
        let images: Vec<Frame> = (0..c["images"].as_u64().unwrap()).map(|_| frame.clone()).collect();
        let input = DecideInput {
            text: c["text"].as_str().unwrap(),
            images: &images,
            state: c["state"].as_object().map(|_| &c["state"]),
        };
        assert_eq!(systemone_questions(&qs), c["systemone_questions"]);
        let structured = json!({
            "messages": [["system", PROMPT], ["user", payload(&qs, &input)]],
            "images": images.len(),
            "max_tokens": 800.max(128 * qs.len()),
        });
        assert_eq!(structured, c["structured"], "structured");
        assert_eq!(
            json!({"path": "decisions", "body": decisions_body(&qs, &input)}),
            c["decisions"],
            "decisions"
        );
        let nem = NemotronDecider::new(
            rustfall_brain::decide::remote::NEMOTRON_MODEL,
            "http://127.0.0.1:8000/v1",
        );
        assert_eq!(
            json!({"path": "systemone", "body": nem.body(&qs, &input)}),
            c["nemotron"],
            "nemotron"
        );
        let jev = JevDecider::new("typesafe/jev-1.14", None, "https://openrouter.ai/api/v1", true);
        let (path, body) = jev.request(&qs, &input, || unreachable!());
        assert_eq!(
            json!({"path": path, "body": body}),
            c["jev_openrouter"],
            "jev via openrouter"
        );
        if images.is_empty() {
            let jev = JevDecider::new("jev-latest", None, "https://api.typesafe.ai/v1", false);
            let (path, body) = jev.request(&qs, &input, || unreachable!());
            assert_eq!(json!({"path": path, "body": body}), c["jev"], "jev");
        }
    }
}
