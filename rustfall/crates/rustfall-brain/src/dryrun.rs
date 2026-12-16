//! The dry-run planner loop: plan every step of a task on one screenshot,
//! post nothing. The screenshot never changes, so each turn tells the model
//! which commands are already "confirmed" and asks for the next ones, as the
//! Python brain's dry-run does.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rustfall_llm::{Frame, Message, Provider, ProviderError, Request, StreamEvent};

use crate::commands::keys::KeyHost;
use crate::commands::{Command, LineParser, Parsed, Rejected};
use crate::prompt::{Platform, PromptOptions, TurnContext, build_context, system_prompt};
use crate::safety::gate::{GateOptions, SafetyGate, Verdict};

pub struct DryRunOptions {
    pub task: String,
    pub frame: Frame,
    pub platform: Platform,
    pub language: String,
    pub max_turns: u32,
    pub max_tokens: u32,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Turn {
        turn: u32,
        max_turns: u32,
    },
    /// A valid command (in frame pixels), planned but not run, with the
    /// safety gate's verdict (offline check: dry-run never calls a decider).
    Command(Command, Verdict),
    /// A line the parser refused; the reason goes back to the model.
    Rejected(Rejected),
    /// A line that is not a command.
    Prose(String),
    TurnDone {
        turn: u32,
        first_token: Option<Duration>,
        total: Duration,
        tokens_in: Option<u64>,
        tokens_out: Option<u64>,
    },
}

#[derive(Debug, PartialEq)]
pub enum Status {
    /// The model wrote `done "summary"`.
    Done(String),
    /// A turn without a single command line.
    NoCommands,
    OutOfTurns,
}

#[derive(Debug)]
pub struct Outcome {
    pub status: Status,
    pub turns: u32,
    pub commands: Vec<String>,
}

pub async fn run(
    provider: &dyn Provider,
    o: &DryRunOptions,
    mut on_event: impl FnMut(Event),
) -> Result<Outcome, ProviderError> {
    let space = provider.coordinate_space();
    let prompt = system_prompt(&PromptOptions {
        space,
        platform: o.platform,
        language: o.language.clone(),
        app_client: false,
        draw: true,
    })
    .map_err(ProviderError::Config)?;
    let mut confirmed: Vec<String> = Vec::new();
    let mut feedback: Vec<String> = Vec::new();
    let host = KeyHost::local();
    let max_turns = o.max_turns.max(1);
    let mut gate = SafetyGate::new(
        None,
        GateOptions {
            platform: Some(o.platform),
            ..Default::default()
        },
    );
    let no_keys = Default::default();
    let task_context = format!("Task: {}", o.task);
    for turn in 1..=max_turns {
        on_event(Event::Turn { turn, max_turns });
        let context = build_context(&TurnContext {
            task: &o.task,
            width: o.frame.width,
            height: o.frame.height,
            t: 0.0,
            turn,
            max_turns,
            held: "none",
            confirmed: &confirmed,
            feedback: &feedback,
            dry_run: true,
            space,
        });
        let req = Request {
            messages: vec![Message::system(prompt.clone()), Message::user(context)],
            images: if provider.supports_images() {
                vec![o.frame.clone()]
            } else {
                vec![]
            },
            max_tokens: o.max_tokens,
        };
        let start = Instant::now();
        let (mut first, mut tin, mut tout) = (None, None, None);
        let (w, h) = (i64::from(o.frame.width), i64::from(o.frame.height));
        let mut parser = LineParser::new(Some(w), Some(h), space, None, host).map_err(ProviderError::Config)?;
        let mut this_turn = 0usize;
        let mut done: Option<String> = None;
        let mut prose_seen = 0usize;
        let mut pending: Vec<Command> = Vec::new();
        let mut stream = provider.stream(req);
        let mut handle = |parsed: Vec<Parsed>,
                          prose: &[String],
                          prose_seen: &mut usize,
                          done: &mut Option<String>,
                          this_turn: &mut usize,
                          pending: &mut Vec<Command>,
                          on_event: &mut dyn FnMut(Event)| {
            for text in &prose[*prose_seen..] {
                if done.is_none() {
                    on_event(Event::Prose(text.clone()));
                }
            }
            *prose_seen = prose.len();
            for p in parsed {
                if done.is_some() {
                    return; // `done` ends the turn: later lines never run
                }
                match p {
                    Parsed::Rejected(r) => {
                        feedback.push(format!(
                            "rejected {}: {}",
                            crate::commands::text::py_repr(&r.raw),
                            r.reason
                        ));
                        on_event(Event::Rejected(r));
                    }
                    Parsed::Command(c) => {
                        *this_turn += 1;
                        confirmed.push(c.as_written().to_string());
                        if c.verb == "done" {
                            *done = Some(c.str("text").to_string());
                        }
                        pending.push(c);
                    }
                }
            }
        };
        while let Some(ev) = stream.next().await {
            match ev? {
                StreamEvent::Headers => {}
                StreamEvent::Text(t) => {
                    first = first.or(Some(start.elapsed()));
                    let parsed = parser.feed(&t);
                    handle(
                        parsed,
                        &parser.prose,
                        &mut prose_seen,
                        &mut done,
                        &mut this_turn,
                        &mut pending,
                        &mut on_event,
                    );
                    for c in pending.drain(..) {
                        let v = gate.assess(&c, None, &task_context, "", &[], &no_keys, true).await;
                        let v = gate
                            .finalize(&c, v, None::<fn(&Command, &Verdict) -> std::future::Ready<bool>>)
                            .await;
                        on_event(Event::Command(c, v));
                    }
                }
                StreamEvent::Usage { input, output } => {
                    tin = input.or(tin);
                    tout = output.or(tout);
                }
            }
            if done.is_some() {
                break;
            }
        }
        let parsed = parser.flush();
        handle(
            parsed,
            &parser.prose,
            &mut prose_seen,
            &mut done,
            &mut this_turn,
            &mut pending,
            &mut on_event,
        );
        for c in pending.drain(..) {
            let v = gate.assess(&c, None, &task_context, "", &[], &no_keys, true).await;
            let v = gate
                .finalize(&c, v, None::<fn(&Command, &Verdict) -> std::future::Ready<bool>>)
                .await;
            on_event(Event::Command(c, v));
        }
        on_event(Event::TurnDone {
            turn,
            first_token: first,
            total: start.elapsed(),
            tokens_in: tin,
            tokens_out: tout,
        });
        if let Some(summary) = done {
            return Ok(Outcome {
                status: Status::Done(summary),
                turns: turn,
                commands: confirmed,
            });
        }
        if this_turn == 0 {
            return Ok(Outcome {
                status: Status::NoCommands,
                turns: turn,
                commands: confirmed,
            });
        }
    }
    Ok(Outcome {
        status: Status::OutOfTurns,
        turns: max_turns,
        commands: confirmed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustfall_llm::adapters::fake::FakeProvider;

    #[tokio::test]
    async fn demo_plans_and_finishes_in_one_turn() {
        let p = FakeProvider::new("demo");
        let o = DryRunOptions {
            task: "hi".into(),
            frame: Frame::solid(800, 600, [9, 9, 9]),
            platform: Platform::Macos,
            language: String::new(),
            max_turns: 6,
            max_tokens: 600,
        };
        let mut events = Vec::new();
        let out = run(&p, &o, |e| events.push(e)).await.unwrap();
        assert_eq!(
            out.status,
            Status::Done("dry run finished, nothing was sent to your apps".into())
        );
        assert_eq!(out.turns, 1);
        // 640 360 fits in 800x600, so the demo keeps its usual target.
        assert_eq!(out.commands[1], "move 640 360");
        assert_eq!(out.commands.len(), 5);
        assert!(matches!(events.first(), Some(Event::Turn { turn: 1, max_turns: 6 })));
    }
}
