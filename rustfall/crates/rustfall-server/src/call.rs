//! Control-channel operations on a session (`Session.call` in
//! server/session.py): what `freefall mcp` asks of the app's brain.

use std::sync::Arc;
use std::time::Duration;

use rustfall_brain::decide::{Answer, DecideInput, Kind, Question, decider_spec, get_decider};
use rustfall_brain::screen::FrameSource;
use rustfall_config::Env;
use serde_json::{Map, Value, json};

use crate::session::{Session, SessionError};

fn why(e: SessionError) -> String {
    match e {
        SessionError::Bad(w) => w,
        other => other.message(),
    }
}

fn question(v: &Value) -> Result<Question, String> {
    let q = v.as_object().ok_or("invalid question")?;
    let text = |k: &str| q.get(k).and_then(Value::as_str).map(str::to_string);
    let kind = match q.get("kind").and_then(Value::as_str) {
        Some("predicate") => Kind::Predicate,
        Some("choice") => Kind::Choice,
        Some("score") => Kind::Score,
        _ => return Err("invalid question".into()),
    };
    let options = match q.get("options") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(
            a.iter()
                .map(|o| o.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or("invalid question")?,
        ),
        Some(_) => return Err("invalid question".into()),
    };
    let levels = match q.get("levels") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|l| u32::try_from(l).ok())
                .ok_or("invalid question")?,
        ),
    };
    Ok(Question {
        name: text("name").ok_or("invalid question")?,
        kind,
        instructions: text("instructions").ok_or("invalid question")?,
        options,
        levels,
    })
}

/// Python's `asdict(answer)`.
fn answer_json(a: &Answer) -> Value {
    let probabilities = a.probabilities.as_ref().map(|p| {
        let m: Map<String, Value> = p.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        Value::Object(m)
    });
    json!({"name": a.name, "kind": a.kind, "probability": a.probability, "choice": a.choice,
           "probabilities": probabilities, "score": a.score, "latency_ms": a.latency_ms,
           "backend": a.backend, "confidence": a.confidence})
}

fn opt_str<'a>(args: &'a Map<String, Value>, k: &str) -> Result<Option<&'a str>, String> {
    match args.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("invalid {k}")),
    }
}

impl Session {
    /// One control operation. Errors are short and say what to fix.
    pub async fn call(self: &Arc<Self>, op: &str, args: Map<String, Value>) -> Result<Value, String> {
        match op {
            "observe" => {
                if self.ring.wait_first(Duration::from_secs(5)).await.is_none() {
                    return Err("no screen frame".into());
                }
                let f = self.ring.newest().ok_or("no screen frame")?;
                Ok(
                    json!({"jpeg": f.image.b64(), "seq": f.seq, "label": self.status(), "mode": self.mode(),
                          "tasks": self.task_list()}),
                )
            }
            "tasks" => Ok(self.task_list()),
            "task_status" => {
                let id = args.get("id").and_then(Value::as_i64).ok_or("unknown task")?;
                self.task_described(id).ok_or_else(|| "unknown task".into())
            }
            "set_mode" => {
                let mode = opt_str(&args, "mode")?.ok_or("invalid mode")?;
                self.set_mode(mode).map_err(why)?;
                Ok(json!({"mode": self.mode()}))
            }
            "stop" => {
                self.stop(true).await;
                Ok(json!({"stopped": true}))
            }
            "run_task" => {
                let text = opt_str(&args, "text")?.ok_or("empty task")?;
                if opt_str(&args, "provider")?.is_some() || opt_str(&args, "decider")?.is_some() {
                    return Err("provider and decider overrides are not in Rustfall yet: set them in config".into());
                }
                if let Some(mode) = opt_str(&args, "mode")? {
                    self.set_mode(mode).map_err(why)?;
                }
                // An MCP client, not the user.
                self.start(text, None, false).map_err(why)
            }
            "act" => {
                let lines = args
                    .get("lines")
                    .and_then(Value::as_array)
                    .and_then(|a| {
                        a.iter()
                            .map(|l| l.as_str().map(str::to_string))
                            .collect::<Option<Vec<_>>>()
                    })
                    .ok_or("invalid command batch")?;
                let rx = self.act_job(lines).map_err(why)?;
                let out = rx.await;
                self.label("Listening");
                match out {
                    Ok(r) => r.map(|done| json!(done)),
                    Err(_) => Err("interrupted".into()),
                }
            }
            "decide" => {
                let questions = args
                    .get("questions")
                    .and_then(Value::as_array)
                    .ok_or("invalid question")?
                    .iter()
                    .map(question)
                    .collect::<Result<Vec<_>, _>>()?;
                let env: &dyn Env = self.cfg.env.as_ref();
                let decider = get_decider(&decider_spec(&self.cfg.cfg, env), &self.cfg.cfg, env)?;
                // The newest frame goes to the decider's model: the menu bar
                // shows Thinking meanwhile. A running task keeps its label.
                let before = self.status();
                let thinking = before == "Listening";
                if thinking {
                    self.label("Thinking");
                }
                let images: Vec<rustfall_llm::Frame> = self.ring.latest(1).iter().map(|f| f.image.clone()).collect();
                let input = DecideInput {
                    text: "",
                    images: &images,
                    state: None,
                };
                let answers = decider.decide(&questions, input).await;
                if thinking && self.status() == "Thinking" {
                    self.label(&before);
                }
                let answers = answers.map_err(|e| e.to_string())?;
                Ok(Value::Array(answers.iter().map(answer_json).collect()))
            }
            _ => Err("unknown operation".into()),
        }
    }
}
