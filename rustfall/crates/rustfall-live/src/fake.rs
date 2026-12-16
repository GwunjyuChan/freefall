//! Scripted live backend for tests and offline runs (live/fake.py), no network.
//!
//! It behaves like a realtime model from the outside: it listens to the audio
//! it is sent (energy VAD), and when an utterance ends (`silence_ms` of quiet
//! after speech) it waits `think_s` and calls the next scripted tools.
//! Everything around it is real: audio path, frame pacing, tools, the AX
//! resolver, the safety gate and the client's execution.
//!
//! Spec: `fake:fixture` (the FixtureApp request: search for Jev, then open
//! the second result) or `fake:<anything>` with a script passed in code.

use std::sync::{Arc, Mutex};

use rustfall_brain::screen::ScreenFrame;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::base::{BoxFut, LiveBackend, LiveEvent, ToolSpec, Usage, VOICE_THRESHOLD, voiced};

/// One utterance's answer: tool calls in order.
pub type Script = Vec<Vec<(String, Map<String, Value>)>>;

fn call(name: &str, args: Value) -> (String, Map<String, Value>) {
    (name.to_string(), args.as_object().cloned().unwrap_or_default())
}

/// Search for Jev, then open the second result and check it opened.
pub fn fixture_script() -> Script {
    vec![
        vec![call(
            "act",
            json!({"lines": ["click @\"search field\"", "type \"Jev\"", "press enter"]}),
        )],
        vec![
            call("act", json!({"lines": ["click @\"second result\""]})),
            call("check", json!({"question": "Is the second result opened?"})),
        ],
    ]
}

#[derive(Default)]
struct State {
    speaking: bool,
    quiet_s: f64,
    utterance: usize,
    calls: u64,
}

pub struct FakeLiveBackend {
    pub model: String,
    script: Script,
    silence_s: f64,
    think_s: f64,
    tx: mpsc::UnboundedSender<LiveEvent>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<LiveEvent>>>,
    st: Mutex<State>,
    pub system: Mutex<String>,
    pub tools: Mutex<Vec<String>>,
    pub frames_sent: Mutex<u64>,
    /// Every tool result the agent sent back, in order.
    pub results: Arc<Mutex<Vec<(String, Value)>>>,
    pub texts: Mutex<Vec<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl FakeLiveBackend {
    pub fn new(model: &str, script: Option<Script>, silence_ms: u64, think_s: f64) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            model: if model.is_empty() {
                "fixture".into()
            } else {
                model.into()
            },
            script: script.unwrap_or_else(fixture_script),
            silence_s: silence_ms as f64 / 1000.0,
            think_s,
            tx,
            rx: Mutex::new(Some(rx)),
            st: Mutex::new(State::default()),
            system: Mutex::new(String::new()),
            tools: Mutex::new(Vec::new()),
            frames_sent: Mutex::new(0),
            results: Arc::new(Mutex::new(Vec::new())),
            texts: Mutex::new(Vec::new()),
        }
    }

    /// Put an event on the stream as if the model sent it.
    pub fn inject(&self, ev: LiveEvent) {
        let _ = self.tx.send(ev);
    }

    fn put(&self, ev: LiveEvent) {
        let _ = self.tx.send(ev);
    }
}

impl LiveBackend for FakeLiveBackend {
    fn name(&self) -> String {
        format!("fake:{}", self.model)
    }

    fn model(&self) -> String {
        self.model.clone()
    }

    fn max_fps(&self) -> f64 {
        1.0
    }

    fn audio_rate(&self) -> u32 {
        24_000
    }

    fn connect<'a>(&'a self, system: &'a str, tools: &'a [ToolSpec]) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            *lock(&self.system) = system.to_string();
            *lock(&self.tools) = tools.iter().map(|t| t.name.to_string()).collect();
            Ok(())
        })
    }

    fn send_audio<'a>(&'a self, pcm: &'a [u8], rate: u32) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let dur = pcm.len() as f64 / 2.0 / f64::from(rate.max(1));
            let mut st = lock(&self.st);
            if voiced(pcm, VOICE_THRESHOLD) {
                if !st.speaking {
                    st.speaking = true;
                    self.put(LiveEvent::Activity(true));
                }
                st.quiet_s = 0.0;
                return Ok(());
            }
            if !st.speaking {
                return Ok(());
            }
            st.quiet_s += dur;
            if st.quiet_s >= self.silence_s {
                st.speaking = false;
                self.put(LiveEvent::Activity(false));
                self.put(LiveEvent::TranscriptIn {
                    text: format!("(utterance {})", st.utterance + 1),
                    final_: true,
                });
                if let Some(calls) = self.script.get(st.utterance) {
                    let mut events = Vec::new();
                    for (name, args) in calls {
                        st.calls += 1;
                        events.push(LiveEvent::ToolCall {
                            call_id: format!("call_{}", st.calls),
                            name: name.clone(),
                            args: args.clone(),
                        });
                    }
                    events.push(LiveEvent::TurnComplete);
                    let (tx, think) = (self.tx.clone(), self.think_s);
                    tokio::spawn(async move {
                        if think > 0.0 {
                            tokio::time::sleep(std::time::Duration::from_secs_f64(think)).await;
                        }
                        for e in events {
                            let _ = tx.send(e);
                        }
                    });
                }
                st.utterance += 1;
            }
            Ok(())
        })
    }

    fn send_frame<'a>(&'a self, _frame: &'a ScreenFrame, _note: &'a str) -> BoxFut<'a, Result<bool, String>> {
        Box::pin(async move {
            *lock(&self.frames_sent) += 1;
            Ok(true)
        })
    }

    fn send_text<'a>(&'a self, text: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            lock(&self.texts).push(text.to_string());
            self.put(LiveEvent::TranscriptOut("ok".into()));
            self.put(LiveEvent::TurnComplete);
            Ok(())
        })
    }

    fn send_tool_result<'a>(
        &'a self,
        _call_id: &'a str,
        name: &'a str,
        result: &'a Value,
    ) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            lock(&self.results).push((name.to_string(), result.clone()));
            self.put(LiveEvent::Usage(Usage::default()));
            Ok(())
        })
    }

    fn events(&self) -> Option<mpsc::UnboundedReceiver<LiveEvent>> {
        lock(&self.rx).take()
    }

    fn close(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            self.put(LiveEvent::Closed);
        })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
