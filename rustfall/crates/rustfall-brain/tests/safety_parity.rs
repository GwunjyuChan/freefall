//! The Rust safety gate, offline decider and redaction against the Python
//! ones. Fixtures: `scripts/gen_safety_fixtures.py` (make rustfall-fixtures).

use std::collections::BTreeSet;

use rustfall_brain::commands::Command;
use rustfall_brain::decide::local::{answer, imperative, normalize, readings, risk_level, risky};
use rustfall_brain::decide::{self, Answer, DecideError, DecideFuture, Decider, Kind};
use rustfall_brain::prompt::Platform;
use rustfall_brain::safety::gate::{
    self, GateOptions, SafetyGate, Verdict, fast_name_ok, leaves_field_at, normalize_for_deny, plain_line,
};
use rustfall_llm::redact::redact;
use serde_json::{Map, Value, json};

fn fixtures() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/safety.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn check(failures: &[String], total: usize, what: &str) {
    let shown: Vec<&String> = failures.iter().take(40).collect();
    assert!(
        failures.is_empty(),
        "{} of {total} {what} differ:\n{}",
        failures.len(),
        shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn text_rules_match_python() {
    let data = fixtures();
    let cases = data["texts"].as_array().unwrap();
    let mut failures = Vec::new();
    for c in cases {
        let s = c["text"].as_str().unwrap();
        let got = json!({
            "text": s,
            "normalize": normalize(s),
            "readings": readings(s),
            "risky": risky(s),
            "imperative": imperative(s),
            "risk_level": risk_level(s, 5),
            "risk_level3": risk_level(s, 3),
            "fast_name_ok": fast_name_ok(s),
            "plain_line": plain_line(s),
            "normalize_for_deny": normalize_for_deny(s),
            "deny": gate::deny_text(s),
            "windows_deny": gate::windows_deny_text(s),
            "backs_out": rustfall_brain::decide::local::BACKS_OUT.matches_at_start(s),
            "leaves_field_at": leaves_field_at(s).map_or(-1, |i| i as i64),
        });
        if &got != c {
            let diff: Vec<String> = got
                .as_object()
                .unwrap()
                .iter()
                .filter(|(k, v)| &c[k.as_str()] != *v)
                .map(|(k, v)| format!("{k}: python {} rust {v}", c[k.as_str()]))
                .collect();
            failures.push(format!("{s:?}: {}", diff.join("; ")));
        }
    }
    check(&failures, cases.len(), "texts");
}

#[test]
fn redaction_matches_python() {
    let data = fixtures();
    let secret = data["secret"].as_str().unwrap().to_string();
    let cases = data["redactions"].as_array().unwrap();
    let rev = |v: &Value| v.as_str().unwrap().chars().rev().collect::<String>();
    let mut failures = Vec::new();
    for c in cases {
        let (text, want) = (rev(&c["text_rev"]), rev(&c["out_rev"]));
        let got = redact(&text, std::slice::from_ref(&secret));
        if got != want {
            // Reversed, like the fixture, so no key-shaped text is printed.
            failures.push(format!(
                "python {:?}\n  rust   {:?}",
                c["out_rev"],
                got.chars().rev().collect::<String>()
            ));
        }
    }
    check(&failures, cases.len(), "redactions");
}

#[test]
fn local_decider_matches_python() {
    let data = fixtures();
    let cases = data["local"].as_array().unwrap();
    let mut failures = Vec::new();
    for c in cases {
        let text = c["text"].as_str().unwrap();
        let opts: Vec<String> = serde_json::from_value(c["options"].clone()).unwrap();
        let qs = [
            decide::addressed_to_agent(),
            decide::needs_replan(),
            decide::step_done(),
            decide::target(opts),
            decide::risk(5),
            decide::risk(3),
        ];
        let got: Vec<Value> = answer(&qs, text)
            .iter()
            .map(|a| {
                json!({
                    "name": a.name, "kind": a.kind, "probability": a.probability, "choice": a.choice,
                    "probabilities": a.probabilities, "score": a.score,
                })
            })
            .collect();
        if json!(got) != c["answers"] {
            failures.push(format!("{text:?}\n  python {}\n  rust   {}", c["answers"], json!(got)));
        }
    }
    check(&failures, cases.len(), "decider answers");
    for q in data["questions"].as_array().unwrap() {
        let ours = match q["name"].as_str().unwrap() {
            "addressed_to_agent" => decide::addressed_to_agent(),
            "target" => decide::target(vec!["a".into()]),
            "step_done" => decide::step_done(),
            "risk" => decide::risk(5),
            _ => decide::needs_replan(),
        };
        assert_eq!(ours.instructions, q["instructions"].as_str().unwrap());
        assert_eq!(ours.kind.as_str(), q["kind"].as_str().unwrap());
    }
}

/// The scripted remote decider of the fixture.
struct Scripted(Value);

impl Decider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn text_only(&self) -> bool {
        self.0["text_only"].as_bool().unwrap_or(false)
    }
    fn decide<'a>(&'a self, questions: &'a [decide::Question], _input: decide::DecideInput<'a>) -> DecideFuture<'a> {
        Box::pin(async move {
            match self.0["kind"].as_str().unwrap() {
                "malformed" => Err(DecideError::Malformed("bad".into())),
                "fail" => Err(DecideError::Failed {
                    kind: "ConnectionError".into(),
                    message: "down".into(),
                }),
                "none" => Ok(vec![]),
                k => {
                    let name = if k == "wrong_name" {
                        "other"
                    } else {
                        questions[0].name.as_str()
                    };
                    let mut a = Answer::new(name, Kind::Score, "scripted");
                    a.score = match self.0.get("score") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(v.clone()),
                    };
                    Ok(vec![a])
                }
            }
        })
    }
}

fn command(v: &Value) -> Command {
    Command::new(
        v["verb"].as_str().unwrap(),
        v["args"].as_object().unwrap().clone(),
        v["raw"].as_str().unwrap(),
        0,
    )
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap().to_string())
        .collect()
}

fn verdict(v: Option<&Verdict>) -> Value {
    match v {
        None => Value::Null,
        Some(v) => json!({
            "action": v.action.as_str(), "reason": v.reason, "risk": v.risk, "backend": v.backend, "fast": v.fast,
        }),
    }
}

fn gate_for(c: &Value, decider: Option<std::sync::Arc<dyn Decider>>, mode: &str) -> SafetyGate {
    let g = SafetyGate::new(
        decider,
        GateOptions {
            platform: Platform::parse(c["platform"].as_str().unwrap()),
            confirmations: c["confirmations"].as_bool().unwrap_or(true),
            fast_path: c["fast_path"].as_bool().unwrap_or(true),
            mode: mode.into(),
            ..Default::default()
        },
    );
    if let Some(h) = c.get("gate_held") {
        g.set_held(keys(h));
    }
    g
}

type Confirm = fn(&Command, &Verdict) -> std::future::Ready<bool>;

#[tokio::test]
async fn gate_matches_python() {
    let data = fixtures();
    let cases = data["gate"].as_array().unwrap();
    let mut failures = Vec::new();
    for c in cases {
        let cmd = command(&c["cmd"]);
        let held = keys(&c["held"]);
        let under = c["under"].as_str().unwrap();
        let targets: Vec<Map<String, Value>> = c["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_object().unwrap().clone())
            .collect();
        let context = c["context"].as_str().unwrap();
        let mode = c["mode"].as_str().unwrap();
        let decider: Option<std::sync::Arc<dyn Decider>> = if c["decider"].is_null() {
            None
        } else {
            Some(std::sync::Arc::new(Scripted(c["decider"].clone())))
        };
        let g = gate_for(c, decider, mode);
        let assessed = g.assess(&cmd, None, context, under, &targets, &held, true).await;
        let fin = g.finalize(&cmd, assessed.clone(), None::<Confirm>).await;
        let plain = gate_for(c, None, mode);
        let got = json!({
            "assess": verdict(Some(&assessed)),
            "final": verdict(Some(&fin)),
            "held_after": g.held(),
            "rule_check": verdict(plain.rule_check(&cmd, &held).as_ref()),
            "needs_risk_check": plain.needs_risk_check(&cmd, &held),
            "floor": SafetyGate::floor(&cmd, under, &targets),
            "fast_allow": plain.fast_allow(&cmd, &held),
        });
        let diff: Vec<String> = got
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, v)| &c[k.as_str()] != *v)
            .map(|(k, v)| format!("  {k}: python {} rust {v}", c[k.as_str()]))
            .collect();
        if !diff.is_empty() {
            failures.push(format!(
                "{} on {} held {held:?} decider {}\n{}",
                cmd.raw,
                c["platform"],
                c["decider"],
                diff.join("\n")
            ));
        }
    }
    check(&failures, cases.len(), "gate cases");
}

#[tokio::test]
async fn gate_sequences_match_python() {
    let data = fixtures();
    let cases = data["sequences"].as_array().unwrap();
    let mut failures = Vec::new();
    for c in cases {
        let g = gate_for(c, None, "mutating");
        for step in c["steps"].as_array().unwrap() {
            let cmd = command(&step["cmd"]);
            let a = g.assess(&cmd, None, "", "", &[], &BTreeSet::new(), true).await;
            let f = g.finalize(&cmd, a, None::<Confirm>).await;
            let got = json!({"final": verdict(Some(&f)), "held_after": g.held()});
            if got["final"] != step["final"] || got["held_after"] != step["held_after"] {
                failures.push(format!(
                    "{}: python {} rust {got}",
                    cmd.raw,
                    json!([&step["final"], &step["held_after"]])
                ));
            }
        }
    }
    check(&failures, cases.len(), "sequences");
}
