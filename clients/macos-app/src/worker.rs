//! One brain session on its own thread: connect, send what the user types,
//! answer the brain (frames, commands, element tables) until the app quits
//! or the user stops. The menu bar never blocks on it; the two sides talk
//! through channels.
//!
//! Esc twice (from the input tap) or the menu's Stop ends the session for
//! good, as in every Freefall client; the next task opens a new one.

use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::{CaptureScope, TargetBinding};
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::{UserEvent, UserEventKind};
use freefall_client_core::session::{Client, ClientConfig, UserMonitor};
use freefall_client_core::transport::{Transport, WsTransport};

/// What the app asks of the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Text(String),
    /// Push to talk: a chunk of PCM16 24 kHz mono.
    Audio(Vec<u8>),
    /// The user let go of the talk key.
    AudioEnd,
    /// Stop everything now (the same as Esc twice).
    Stop,
    /// End the session quietly (settings changed, app quits).
    Close,
}

/// What the session tells the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Connected {
        brain: String,
        provider: Option<String>,
    },
    /// `computer.label.updated`: what the agent is doing, in a few words.
    Label(String),
    Said(String),
    /// A task changed state: active, queued, done, stopped.
    Task {
        state: String,
        title: String,
    },
    BrainError(String),
    /// The session ended: None when closed or stopped by the user, else why.
    Ended {
        stopped: bool,
        error: Option<String>,
    },
}

pub struct Spec {
    pub url: String,
    pub client_name: String,
    pub mode: Mode,
    /// Private mode: the app name and the instance it resolved to.
    pub private: Option<(String, TargetBinding)>,
    pub ui_language: String,
}

/// How often a frame goes out while a task runs, and while idle.
const BUSY_FRAME: Duration = Duration::from_secs(1);
const IDLE_FRAME: Duration = Duration::from_secs(5);

fn escape_twice() -> [UserEvent; 2] {
    let e = UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t: 0.0,
    };
    [e, e]
}

/// Run until closed, stopped or failed. Always ends with `Event::Ended`.
pub fn run(spec: Spec, backends: Backends, monitor: UserMonitor, cmds: Receiver<Cmd>, events: Sender<Event>) {
    let result = session(&spec, backends, monitor, &cmds, &events);
    let ended = match result {
        Ok(stopped) => Event::Ended { stopped, error: None },
        Err(e) => Event::Ended {
            stopped: false,
            error: Some(e),
        },
    };
    let _ = events.send(ended);
}

fn session(
    spec: &Spec,
    backends: Backends,
    monitor: UserMonitor,
    cmds: &Receiver<Cmd>,
    events: &Sender<Event>,
) -> Result<bool, String> {
    let mut cfg = ClientConfig::new(&spec.client_name);
    cfg.mode = spec.mode;
    cfg.ui_language = Some(spec.ui_language.clone());
    if let Some((name, binding)) = &spec.private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: *binding,
            name: name.clone(),
        };
    }
    let t = WsTransport::connect(&spec.url, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    c.set_user_monitor(monitor);
    let created = c.start(Duration::from_secs(10))?;
    let _ = events.send(Event::Connected {
        brain: created.brain,
        provider: created.provider,
    });
    drive(&mut c, cmds, events)
}

/// The loop, generic over the transport so tests can run it in memory.
pub fn drive<T: Transport>(c: &mut Client<T>, cmds: &Receiver<Cmd>, events: &Sender<Event>) -> Result<bool, String> {
    c.capture_once()?;
    let mut last_frame = Instant::now();
    let mut busy = false;
    let (mut said, mut labels) = (c.said.len(), c.labels.len());
    loop {
        // Every command waiting, so push-to-talk audio never falls behind.
        loop {
            match cmds.try_recv() {
                Ok(Cmd::Text(text)) => {
                    c.capture_once()?;
                    last_frame = Instant::now();
                    c.send_text(&text)?;
                    busy = true;
                }
                Ok(Cmd::Audio(pcm)) => c.send_audio(&pcm)?,
                Ok(Cmd::AudioEnd) => {
                    // A fresh frame first: the spoken task plans on it.
                    c.capture_once()?;
                    last_frame = Instant::now();
                    c.end_audio()?;
                    busy = true;
                }
                Ok(Cmd::Stop) => {
                    for e in escape_twice() {
                        c.on_user_event(e)?;
                    }
                }
                Ok(Cmd::Close) | Err(TryRecvError::Disconnected) => {
                    c.release_input();
                    return Ok(false);
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        c.poll_user()?;
        if c.stopped() {
            c.release_input();
            return Ok(true);
        }
        let event = c.pump(Duration::from_millis(100))?;
        if c.stopped() {
            c.release_input();
            return Ok(true);
        }
        match event {
            Some(BrainEvent::TaskUpdated(t)) => {
                busy = matches!(t.state.as_str(), "active" | "queued");
                let _ = events.send(Event::Task {
                    state: t.state,
                    title: t.title,
                });
            }
            Some(BrainEvent::Error(e)) => {
                let _ = events.send(Event::BrainError(e.message));
            }
            _ => {}
        }
        for s in &c.said[said..] {
            let _ = events.send(Event::Said(s.clone()));
        }
        for l in &c.labels[labels..] {
            let _ = events.send(Event::Label(l.clone()));
        }
        (said, labels) = (c.said.len(), c.labels.len());
        let every = if busy { BUSY_FRAME } else { IDLE_FRAME };
        if last_frame.elapsed() >= every {
            c.capture_once()?;
            last_frame = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::fakes;
    use freefall_client_core::media::{self, MediaKind};
    use freefall_client_core::transport::{Incoming, mem_pair};
    use std::sync::mpsc::channel;

    fn created() -> String {
        r#"{"type":"session.created","id":"e1","session":"s_1","ts":1.0,"data":{"session":"s_1","brain":"rustfall/0.2","provider":"ollama:qwen2.5vl:7b"}}"#.into()
    }

    fn texts(brain: &mut impl Transport) -> String {
        let mut sent = Vec::new();
        while let Ok(Some(m)) = brain.recv(Duration::from_millis(50)) {
            match m {
                Incoming::Text(t) => sent.push(t),
                Incoming::Binary(_) => {}
                Incoming::Closed => break,
            }
        }
        sent.join("\n")
    }

    #[test]
    fn texts_go_out_replies_come_back_and_stop_ends_the_session() {
        let (client_end, mut brain) = mem_pair();
        brain.send_text(created()).unwrap();
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        cmd_tx.send(Cmd::Text("open notes".into())).unwrap();
        for m in [
            r#"{"type":"computer.label.updated","id":"e2","session":"s_1","ts":1.1,"data":{"label":"Opening Notes"}}"#,
            r#"{"type":"say","id":"e3","session":"s_1","ts":1.2,"data":{"text":"Notes is open."}}"#,
            r#"{"type":"task.updated","id":"e4","session":"s_1","ts":1.3,"data":{"task_id":1,"state":"done","title":"open notes"}}"#,
        ] {
            brain.send_text(m.into()).unwrap();
        }
        // The session lives on its own thread, as in the app.
        let handle = std::thread::spawn(move || {
            let mut cfg = ClientConfig::new("freefall-macos/0.1");
            cfg.ui_language = Some("zh-Hans".into());
            let mut c = Client::new(cfg, client_end, fakes::backends(None).0);
            c.start(Duration::from_secs(1))?;
            drive(&mut c, &cmd_rx, &ev_tx)
        });
        let mut got = Vec::new();
        while got.len() < 3 {
            got.push(ev_rx.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        assert!(got.contains(&Event::Label("Opening Notes".into())));
        assert!(got.contains(&Event::Said("Notes is open.".into())));
        assert!(got.contains(&Event::Task {
            state: "done".into(),
            title: "open notes".into()
        }));
        cmd_tx.send(Cmd::Stop).unwrap();
        assert_eq!(handle.join().unwrap(), Ok(true), "Stop is Esc twice: the session ends");
        let all = texts(&mut brain);
        assert!(all.contains("\"ui_language\":\"zh-Hans\""), "{all}");
        assert!(all.contains("open notes"));
        assert!(all.contains("computer.input.nack"));
    }

    #[test]
    fn push_to_talk_sends_audio_frames_then_the_end_event() {
        let (client_end, mut brain) = mem_pair();
        brain.send_text(created()).unwrap();
        let mut c = Client::new(
            ClientConfig::new("freefall-macos/0.1"),
            client_end,
            fakes::backends(None).0,
        );
        c.start(Duration::from_secs(1)).unwrap();
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, _ev_rx) = channel();
        cmd_tx.send(Cmd::Audio(vec![1, 0, 2, 0])).unwrap();
        cmd_tx.send(Cmd::Audio(vec![3, 0])).unwrap();
        cmd_tx.send(Cmd::AudioEnd).unwrap();
        cmd_tx.send(Cmd::Close).unwrap();
        assert_eq!(drive(&mut c, &cmd_rx, &ev_tx), Ok(false));
        let mut audio = Vec::new();
        let mut end_after_audio = false;
        while let Ok(Some(m)) = brain.recv(Duration::from_millis(50)) {
            match m {
                Incoming::Binary(b) => {
                    let (kind, _, seq, payload) = media::decode(&b).unwrap();
                    if kind == MediaKind::AudioIn {
                        audio.push((seq, payload.to_vec()));
                    }
                }
                Incoming::Text(t) if t.contains("input.audio.end") => end_after_audio = audio.len() == 2,
                Incoming::Text(_) => {}
                Incoming::Closed => break,
            }
        }
        assert_eq!(audio, vec![(1, vec![1, 0, 2, 0]), (2, vec![3, 0])]);
        assert!(end_after_audio, "input.audio.end follows the audio");
        assert!(c.send_audio(&[1]).is_err(), "half a sample");
    }

    #[test]
    fn close_ends_quietly() {
        let (client_end, mut brain) = mem_pair();
        brain.send_text(created()).unwrap();
        let mut c = Client::new(
            ClientConfig::new("freefall-macos/0.1"),
            client_end,
            fakes::backends(None).0,
        );
        c.start(Duration::from_secs(1)).unwrap();
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, _ev_rx) = channel();
        cmd_tx.send(Cmd::Close).unwrap();
        assert_eq!(drive(&mut c, &cmd_rx, &ev_tx), Ok(false));
        drop(cmd_tx);
    }
}
