//! Decider contract: bounded, typed judgments answered by a fast backend
//! (src/freefall/decide/base.py). The offline heuristic is [`local`]; the
//! remote backends (OpenAI Decisions, structured output, Jev, Nemotron)
//! come with the live loop.

pub mod local;
pub mod remote;
pub mod structured;

use std::future::Future;
use std::pin::Pin;

use rustfall_llm::Frame;
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Predicate,
    Choice,
    Score,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Predicate => "predicate",
            Kind::Choice => "choice",
            Kind::Score => "score",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Question {
    pub name: String,
    pub kind: Kind,
    pub instructions: String,
    pub options: Option<Vec<String>>,
    /// For a score: 2-10 levels.
    pub levels: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub name: String,
    pub kind: String,
    pub probability: Option<f64>,
    pub choice: Option<String>,
    /// Choice probabilities, in option order.
    pub probabilities: Option<Vec<(String, f64)>>,
    /// 0 .. levels-1, as the backend sent it: a remote backend may send
    /// anything (a string, a boolean), which the gate refuses.
    pub score: Option<Value>,
    pub latency_ms: f64,
    pub backend: String,
    pub confidence: Option<f64>,
}

impl Answer {
    pub fn new(name: &str, kind: Kind, backend: &str) -> Self {
        Self {
            name: name.into(),
            kind: kind.as_str().into(),
            backend: backend.into(),
            ..Default::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DecideError {
    /// The backend answered with nothing usable. Fails closed: the gate
    /// asks instead of falling back to the offline check.
    #[error("malformed decision: {0}")]
    Malformed(String),
    /// The backend could not be reached or failed.
    #[error("{kind}: {message}")]
    Failed { kind: String, message: String },
}

/// What a decider judges: text, screenshots and structured state.
#[derive(Clone, Copy, Default)]
pub struct DecideInput<'a> {
    pub text: &'a str,
    pub images: &'a [Frame],
    pub state: Option<&'a Value>,
}

impl<'a> DecideInput<'a> {
    pub fn text(text: &'a str) -> Self {
        Self {
            text,
            images: &[],
            state: None,
        }
    }
}

pub type DecideFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Answer>, DecideError>> + Send + 'a>>;

pub trait Decider: Send + Sync {
    fn name(&self) -> &str;
    /// A backend that cannot see the screen (the gate never lets its score
    /// go below the offline check's).
    fn text_only(&self) -> bool {
        false
    }
    fn decide<'a>(&'a self, questions: &'a [Question], input: DecideInput<'a>) -> DecideFuture<'a>;
}

fn question(name: &str, kind: Kind, instructions: &str) -> Question {
    Question {
        name: name.into(),
        kind,
        instructions: instructions.into(),
        options: None,
        levels: None,
    }
}

pub fn addressed_to_agent() -> Question {
    question(
        "addressed_to_agent",
        Kind::Predicate,
        "Is this transcript chunk a request or instruction addressed to the computer assistant (as opposed to \
         background talk, a phone call, or the user talking to someone else)?",
    )
}

pub fn target(options: Vec<String>) -> Question {
    Question {
        options: Some(options),
        ..question(
            "target",
            Kind::Choice,
            "The user referred to something on screen (for example 'this' or 'that'). Which candidate element do \
             they most likely mean?",
        )
    }
}

pub fn step_done() -> Question {
    question(
        "step_done",
        Kind::Predicate,
        "Looking at the latest screenshot, has the expected effect described in the text happened?",
    )
}

pub fn risk(levels: u32) -> Question {
    Question {
        levels: Some(levels),
        ..question(
            "risk",
            Kind::Score,
            "Is executing this computer action right now irreversible and high-risk? High only for: sending a \
             message, email or post (pressing Send, or Return in a message box), deleting files or data, purchases \
             and payments, entering a password or other credentials. Everything else is low, even when it changes \
             something: opening, navigating, scrolling, typing into ordinary fields, editing a draft, saving, \
             closing or quitting an app, dragging, copying, pasting.",
        )
    }
}

pub fn needs_replan() -> Question {
    question(
        "needs_replan",
        Kind::Predicate,
        "Given the latest screenshot and the plan in the text, is the plan stale (the screen changed in a way that \
         makes the remaining steps wrong, e.g. a dialog, error, login wall or a different app appeared)?",
    )
}

/// Scripted answers for tests and offline benchmarks (decide/fake.py):
/// question name -> probability, choice or score.
#[derive(Default)]
pub struct FakeDecider {
    pub answers: Map<String, Value>,
    pub delay: std::time::Duration,
    /// The question names of every call, in order.
    pub calls: std::sync::Mutex<Vec<Vec<String>>>,
}

impl FakeDecider {
    pub fn new(answers: Value) -> Self {
        Self {
            answers: answers.as_object().cloned().unwrap_or_default(),
            ..Default::default()
        }
    }

    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Decider for FakeDecider {
    fn name(&self) -> &str {
        "fake"
    }

    fn decide<'a>(&'a self, questions: &'a [Question], _input: DecideInput<'a>) -> DecideFuture<'a> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(questions.iter().map(|q| q.name.clone()).collect());
        Box::pin(async move {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            Ok(questions
                .iter()
                .map(|q| {
                    let v = self.answers.get(&q.name).filter(|v| !v.is_null());
                    let mut a = Answer::new(&q.name, q.kind, "fake");
                    match q.kind {
                        Kind::Predicate => a.probability = Some(v.and_then(Value::as_f64).unwrap_or(0.5)),
                        Kind::Choice => {
                            a.choice = v
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| q.options.as_ref().and_then(|o| o.first().cloned()))
                        }
                        Kind::Score => a.score = Some(serde_json::json!(v.and_then(Value::as_f64).unwrap_or(0.0))),
                    }
                    a
                })
                .collect())
        })
    }
}

/// Decider kinds by spec prefix (decide/__init__.py DECIDERS).
pub const DECIDERS: &[(&str, &str)] = &[
    ("local", "local"),
    ("heuristic", "local"),
    ("none", "local"),
    ("fake", "fake"),
    ("openai", "openai_decisions"),
    ("openai-decisions", "openai_decisions"),
    ("decisions", "openai_decisions"),
    ("structured", "structured"),
    ("jev", "jev"),
    ("typesafe", "jev"),
    ("nemotron", "nemotron"),
];

/// The decider spec to use: `cfg.decider`, except that the OpenAI
/// Decisions decider (the default) without an OpenAI key falls back to
/// `structured:<cfg.provider>`, so the model the user picked answers the
/// safety and "is it done" questions instead of every check failing for a
/// missing key (a Claude-only setup then marked finished tasks "stopped").
pub fn decider_spec(cfg: &rustfall_config::Config, env: &dyn rustfall_config::Env) -> String {
    let (kind, _) = rustfall_config::split_spec(&cfg.decider);
    let openai = DECIDERS.iter().any(|(k, m)| *k == kind && *m == "openai_decisions");
    let (vendor, _) = rustfall_config::split_spec(&cfg.provider);
    if openai && cfg.api_key("openai", env).is_none() && vendor != "openai" && !cfg.provider.is_empty() {
        return format!("structured:{}", cfg.provider);
    }
    cfg.decider.clone()
}

/// The decider for a spec: `local`, `openai:gpt-6-luna`,
/// `structured:<provider spec>`, `jev[:model]`, `jev:openrouter:<model>`,
/// `nemotron[:model]`, `fake`.
pub fn get_decider(
    spec: &str,
    cfg: &rustfall_config::Config,
    env: &dyn rustfall_config::Env,
) -> Result<std::sync::Arc<dyn Decider>, String> {
    let (kind, rest) = rustfall_config::split_spec(spec);
    let Some((_, module)) = DECIDERS.iter().find(|(k, _)| *k == kind) else {
        let mut known: Vec<&str> = DECIDERS.iter().map(|(k, _)| *k).collect();
        known.sort();
        return Err(format!(
            "unknown decider {}; known: {}",
            crate::commands::text::py_repr(&kind),
            known.join(", ")
        ));
    };
    let base = |vendor: &str, default: &str| -> Result<String, String> {
        let url = cfg.base_url(vendor, env).map_err(|e| e.to_string())?;
        Ok(if url.is_empty() { default.to_string() } else { url })
    };
    Ok(match *module {
        "local" => std::sync::Arc::new(local::LocalDecider),
        "fake" => {
            let answers = env
                .get("FREEFALL_FAKE_ANSWERS")
                .and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok())
                .unwrap_or_default();
            let ms = env
                .get("FREEFALL_FAKE_DECIDE_MS")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            std::sync::Arc::new(FakeDecider {
                answers,
                delay: std::time::Duration::from_secs_f64(ms.max(0.0) / 1000.0),
                ..Default::default()
            })
        }
        "openai_decisions" => {
            if !rest.is_empty() && rest != "gpt-6-luna" {
                return Err("Decisions requires gpt-6-luna".into());
            }
            std::sync::Arc::new(remote::OpenAIDecisions {
                api_key: cfg.api_key("openai", env),
                base_url: base("openai", "https://api.openai.com/v1")?,
            })
        }
        "structured" => {
            let p = rustfall_llm::registry::get_provider(&rest, cfg, env).map_err(|e| e.to_string())?;
            std::sync::Arc::new(structured::StructuredDecider::new(p))
        }
        "jev" => match rest.strip_prefix("openrouter:") {
            Some(model) => std::sync::Arc::new(remote::JevDecider::new(
                model,
                cfg.api_key("openrouter", env),
                &base("openrouter", "https://openrouter.ai/api/v1")?,
                true,
            )),
            None => std::sync::Arc::new(remote::JevDecider::new(
                if rest.is_empty() { "jev-latest" } else { &rest },
                cfg.api_key("typesafe", env),
                &base("typesafe", "https://api.typesafe.ai/v1")?,
                false,
            )),
        },
        _ => std::sync::Arc::new(remote::NemotronDecider::new(
            if rest.is_empty() { remote::NEMOTRON_MODEL } else { &rest },
            &base("nemotron", "http://127.0.0.1:8000/v1")?,
        )),
    })
}

#[cfg(test)]
mod spec_tests {
    use std::collections::BTreeMap;

    use super::decider_spec;

    fn spec(provider: &str, decider: &str, keys: &[&str]) -> String {
        let cfg = rustfall_config::Config {
            provider: provider.into(),
            decider: decider.into(),
            ..Default::default()
        };
        let env: BTreeMap<String, String> = keys.iter().map(|k| (k.to_string(), "k".to_string())).collect();
        decider_spec(&cfg, &env)
    }

    #[test]
    fn openai_decider_without_an_openai_key_uses_the_picked_model() {
        let claude = "anthropic:claude-sonnet-5-5";
        assert_eq!(
            spec(claude, "openai:gpt-6-luna", &["ANTHROPIC_API_KEY"]),
            format!("structured:{claude}")
        );
        assert_eq!(spec(claude, "decisions", &[]), format!("structured:{claude}"));
        // With the key, or for any other decider, nothing changes.
        assert_eq!(
            spec(claude, "openai:gpt-6-luna", &["OPENAI_API_KEY"]),
            "openai:gpt-6-luna"
        );
        assert_eq!(spec(claude, "local", &[]), "local");
        assert_eq!(spec(claude, "structured:ollama:qwen", &[]), "structured:ollama:qwen");
        // An OpenAI planner without a key fails on its own; keep the error there.
        assert_eq!(spec("openai:gpt-6-luna", "openai:gpt-6-luna", &[]), "openai:gpt-6-luna");
    }
}
