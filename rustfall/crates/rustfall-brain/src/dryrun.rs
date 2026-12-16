//! The dry-run planner loop: plan every step of a task on one screenshot,
//! post nothing. The screenshot never changes, so each turn tells the model
//! which commands are already "confirmed" and asks for the next ones, as the
//! Python brain's dry-run does.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rustfall_llm::{Frame, Message, Provider, ProviderError, Request, StreamEvent};

use crate::lines::{Line, LineSplitter, classify};
use crate::prompt::{Platform, PromptOptions, TurnContext, build_context, system_prompt};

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
    Line(Line),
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

fn summary_of(done_line: &str) -> String {
    let rest = done_line
        .trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '_')
        .trim();
    rest.trim_matches('"').to_string()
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
    let max_turns = o.max_turns.max(1);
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
            feedback: &[],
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
        let mut splitter = LineSplitter::new();
        let mut this_turn = 0usize;
        let mut done: Option<String> = None;
        let mut stream = provider.stream(req);
        let mut handle =
            |raw: String, done: &mut Option<String>, this_turn: &mut usize, on_event: &mut dyn FnMut(Event)| {
                if done.is_some() {
                    return;
                }
                if let Some(line) = classify(&raw) {
                    if let Line::Command { verb, text } = &line {
                        *this_turn += 1;
                        confirmed.push(text.clone());
                        if verb == "done" {
                            *done = Some(summary_of(text));
                        }
                    }
                    on_event(Event::Line(line));
                }
            };
        while let Some(ev) = stream.next().await {
            match ev? {
                StreamEvent::Headers => {}
                StreamEvent::Text(t) => {
                    first = first.or(Some(start.elapsed()));
                    for raw in splitter.feed(&t) {
                        handle(raw, &mut done, &mut this_turn, &mut on_event);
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
        if let Some(raw) = splitter.finish() {
            handle(raw, &mut done, &mut this_turn, &mut on_event);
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
