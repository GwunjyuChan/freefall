//! Decider contract: bounded, typed judgments answered by a fast backend
//! (src/freefall/decide/base.py). The offline heuristic is [`local`]; the
//! remote backends (OpenAI Decisions, structured output, Jev, Nemotron)
//! come with the live loop.

pub mod local;

use std::future::Future;
use std::pin::Pin;

use rustfall_llm::Frame;
use serde_json::Value;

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

pub type DecideFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Answer>, DecideError>> + Send + 'a>>;

pub trait Decider: Send + Sync {
    fn name(&self) -> &str;
    /// A backend that cannot see the screen (the gate never lets its score
    /// go below the offline check's).
    fn text_only(&self) -> bool {
        false
    }
    fn decide<'a>(&'a self, questions: &'a [Question], text: &'a str, images: &'a [Frame]) -> DecideFuture<'a>;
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
