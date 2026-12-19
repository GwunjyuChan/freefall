//! The Python brain's loop tests (tests/test_brain.py), ported.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustfall_llm::adapters::fake::FakeProvider;
use serde_json::{Value, json};

use super::*;
use crate::act::events::{EventKind, HeldState};
use crate::act::executor::{DryRunBackend, ExecFuture, Executor};
use crate::decide::{DecideError, DecideFuture, FakeDecider, Kind};
use crate::safety::gate::GateOptions;
use crate::screen::{DisplayGeometry, FrameRing};

const DISPLAY: DisplayGeometry = DisplayGeometry {
    display_id: 1,
    x: 0.0,
    y: 0.0,
    width_pt: 1512.0,
    height_pt: 982.0,
    scale: 2.0,
    is_main: true,
};

fn shot(ring: &FrameRing, t: f64, tag: &[u8]) {
    let mut jpeg = vec![0xff, 0xd8];
    jpeg.extend_from_slice(tag);
    let image = rustfall_llm::Frame {
        jpeg: Arc::new(jpeg),
        width: 1280,
        height: 831,
    };
    let mut f = ScreenFrame::new(image, t);
    f.display = Some(DISPLAY);
    ring.push(f, None);
}

/// After each action a new, changed frame arrives (for the first `pages`
/// actions). It reuses the last frame's time, as a coarse clock can.
struct MovingScreen {
    inner: Arc<Executor>,
    ring: Arc<FrameRing>,
    pages: AtomicUsize,
}

impl CommandSink for MovingScreen {
    fn held(&self) -> HeldState {
        self.inner.held()
    }
    fn killswitch(&self) -> Arc<KillSwitch> {
        self.inner.killswitch.clone()
    }
    fn execute<'a>(&'a self, cmd: &'a Command, frame: Option<&'a ScreenFrame>) -> ExecFuture<'a> {
        Box::pin(async move {
            let res = self.inner.execute(cmd, frame).await;
            if self.pages.load(Ordering::SeqCst) > 0 {
                self.pages.fetch_sub(1, Ordering::SeqCst);
                let t = self.ring.newest().map(|f| f.t).unwrap_or(0.0);
                let seq = self.ring.seq().unwrap_or(0) as u8;
                shot(&self.ring, t, &[b'm', seq]);
            }
            res
        })
    }
    fn release_all(&self) -> Vec<OSEvent> {
        self.inner.release_all()
    }
}

struct Setup {
    brain: Brain,
    provider: Arc<FakeProvider>,
    backend: Arc<DryRunBackend>,
    ring: Arc<FrameRing>,
}

impl Setup {
    fn contexts(&self) -> Vec<String> {
        self.provider
            .calls()
            .iter()
            .map(|r| r.messages[1].content.clone())
            .collect()
    }
    fn kinds(&self) -> Vec<EventKind> {
        self.backend.posted().iter().map(|e| e.kind).collect()
    }
    fn clicks(&self) -> usize {
        self.kinds().iter().filter(|k| **k == EventKind::MouseDown).count()
    }
}

struct Opts {
    decider: Option<Arc<dyn Decider>>,
    delay: Duration,
    cfg: BrainConfig,
    moving: Option<usize>,
    live_gate: bool,
    confirmations: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            decider: None,
            delay: Duration::ZERO,
            cfg: BrainConfig {
                max_turns: 3,
                ..Default::default()
            },
            moving: None,
            live_gate: false,
            confirmations: true,
        }
    }
}

fn fake(answers: Value) -> Arc<dyn Decider> {
    Arc::new(FakeDecider::new(answers))
}

fn make(scripts: &[&str], o: Opts) -> Setup {
    let clock = SessionClock::new();
    let ring = Arc::new(FrameRing::default());
    shot(&ring, clock.now(), b"jpeg");
    let backend = Arc::new(DryRunBackend::default());
    let ks = Arc::new(KillSwitch::default());
    let provider = Arc::new(FakeProvider::scripted(
        scripts.iter().map(|s| s.to_string()).collect(),
        5,
        o.delay,
    ));
    let decider = o.decider.unwrap_or_else(|| fake(json!({"risk": 0, "step_done": 0.9})));
    let executor = Arc::new(Executor::new(backend.clone(), clock, ks, false));
    let sink: Arc<dyn CommandSink> = match o.moving {
        Some(pages) => Arc::new(MovingScreen {
            inner: executor,
            ring: ring.clone(),
            pages: AtomicUsize::new(pages),
        }),
        None => executor,
    };
    let gate = Arc::new(SafetyGate::new(
        Some(decider.clone()),
        GateOptions {
            live: o.live_gate,
            confirmations: o.confirmations,
            ..Default::default()
        },
    ));
    let mut brain = Brain::new(
        provider.clone(),
        Some(decider),
        ring.clone(),
        sink,
        gate,
        clock,
        None,
        o.cfg,
    );
    brain.print = Box::new(|_| {});
    Setup {
        brain,
        provider,
        backend,
        ring,
    }
}

fn live(decider: Option<Arc<dyn Decider>>, cfg: BrainConfig) -> Opts {
    Opts {
        decider: Some(decider.unwrap_or_else(|| fake(json!({"risk": 0, "step_done": 0.1})))),
        cfg: BrainConfig {
            dry_run: false,
            app_response_timeout_s: 0.01,
            max_turns: 6,
            ..cfg
        },
        ..Opts::default()
    }
}

fn cfg() -> BrainConfig {
    BrainConfig {
        max_turns: 3,
        ..Default::default()
    }
}

#[test]
fn the_run_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}
    let s = make(&["done \"ok\"\n"], Opts::default());
    let fut = s.brain.run("t");
    assert_send(&fut);
}

#[tokio::test]
async fn commands_dispatch_while_model_is_still_streaming() {
    let script = format!("click 10 10\n{}\ndone \"ok\"\n", "x".repeat(200));
    let s = make(
        &[&script],
        Opts {
            delay: Duration::from_millis(5),
            ..Default::default()
        },
    );
    let started = std::time::Instant::now();
    let result = s.brain.run("test").await;
    assert_eq!(result.status, RunStatus::Done);
    let first = &result.timings[0];
    let streamed = started.elapsed().as_secs_f64();
    // The click went out long before the provider finished streaming.
    assert!(
        streamed - first.dispatched_t.unwrap() > 0.1,
        "{streamed} {:?}",
        first.dispatched_t
    );
    assert_eq!(
        s.kinds()[..3],
        [EventKind::MouseMove, EventKind::MouseDown, EventKind::MouseUp]
    );
}

#[tokio::test]
async fn lines_after_done_never_run() {
    let s = make(
        &["click 10 10\ndone \"ok\"\nclick 20 20\ntype \"late\"\n"],
        Opts::default(),
    );
    let result = s.brain.run("test").await;
    assert_eq!((result.status, result.commands), (RunStatus::Done, 2));
    let cmds: Vec<&str> = result.timings.iter().map(|t| t.command.as_str()).collect();
    assert_eq!(cmds, ["click 10 10", "done \"ok\""]);
    assert_eq!(s.clicks(), 1);
    assert!(!s.kinds().contains(&EventKind::Unicode));
}

#[tokio::test]
async fn cancelled_run_releases_held_input() {
    let script = format!("hold shift\n{}\n", "x".repeat(2000));
    let s = make(
        &[&script],
        Opts {
            delay: Duration::from_millis(10),
            ..Default::default()
        },
    );
    {
        let run = s.brain.run("t");
        tokio::pin!(run);
        for _ in 0..200 {
            tokio::select! {
                _ = &mut run => panic!("finished early"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if !s.brain.executor.held().keys.is_empty() {
                break;
            }
        }
        assert_eq!(s.brain.executor.held().keys, ["shift"]);
    } // dropped: cancelled
    assert!(s.brain.executor.held().keys.is_empty());
    let last = s.backend.posted().last().cloned().unwrap();
    assert_eq!((last.kind, last.key.as_deref()), (EventKind::KeyUp, Some("shift")));
}

#[tokio::test]
async fn context_carries_held_modifiers_and_confirmed_commands() {
    let s = make(
        &["hold shift\nclick 5 5\n", "release shift\ndone \"ok\"\n"],
        Opts::default(),
    );
    let result = s.brain.run("select things").await;
    assert_eq!((result.status, result.turns), (RunStatus::Done, 2));
    let second = &s.contexts()[1];
    assert!(second.contains("Held modifiers: shift"), "{second}");
    assert!(
        second.contains("click 5 5 (ok, simulated") && !second.contains("would ask user"),
        "{second}"
    );
    assert!(second.contains("Mode: dry-run"));
    assert_eq!(s.brain.executor.held().describe(), "none");
}

#[tokio::test]
async fn rejected_lines_feed_back_and_risky_commands_are_flagged() {
    let decider = Arc::new(FakeDecider::new(json!({"risk": 4})));
    let s = make(
        &["click 99999 1\n", "type \"pay now\"\ndone \"x\"\n"],
        Opts {
            decider: Some(decider.clone()),
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert!(
        s.contexts()[1].contains("rejected 'click 99999 1'"),
        "{}",
        s.contexts()[1]
    );
    let typed = result.timings.iter().find(|t| t.command.starts_with("type")).unwrap();
    assert_eq!(typed.verdict(), "confirm");
    assert_eq!(typed.extra["risk"], json!(1.0));
    assert!(decider.calls()[0].contains(&"risk".to_string()));
}

#[tokio::test]
async fn live_mode_denies_unconfirmed_risky_action() {
    let s = make(
        &["type \"delete everything\"\ndone \"x\"\n"],
        Opts {
            decider: Some(fake(json!({"risk": 4}))),
            cfg: BrainConfig {
                dry_run: false,
                ..cfg()
            },
            live_gate: true,
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert!(s.backend.posted().is_empty());
    assert_eq!(result.timings[0].verdict(), "deny");
}

#[tokio::test]
async fn kill_switch_stops_run() {
    let script = "click 1 1\n".repeat(50);
    let s = make(
        &[&script],
        Opts {
            delay: Duration::from_millis(10),
            ..Default::default()
        },
    );
    let ks = s.brain.killswitch.clone();
    let backend = s.backend.clone();
    let kill = async move {
        while backend.posted().is_empty() {
            tokio::task::yield_now().await;
        }
        ks.trigger("test");
        std::future::pending::<()>().await;
    };
    let result = tokio::select! {
        r = s.brain.run("t") => r,
        _ = kill => unreachable!(),
    };
    assert_eq!(result.status, RunStatus::Stopped);
    assert!(result.timings.len() < 50);
}

#[tokio::test]
async fn step_done_verification_and_timing_table() {
    let decider = Arc::new(FakeDecider::new(json!({"risk": 0, "step_done": 0.9})));
    let s = make(
        &["done \"finished\"\n"],
        Opts {
            decider: Some(decider.clone()),
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert_eq!(result.summary, "finished");
    assert!(decider.calls().iter().any(|c| c.contains(&"step_done".to_string())));
    let table = timing_table(&result.timings);
    assert!(table.contains("obs") && table.contains("done"));
}

#[tokio::test]
async fn no_commands_produces_feedback() {
    let s = make(&["I think I should click.\n", "done \"ok\"\n"], Opts::default());
    s.brain.run("t").await;
    assert!(s.contexts()[1].contains("no valid command lines"));
}

#[tokio::test]
async fn note_and_task_commands_update_store() {
    let s = make(
        &["note \"the button is blue\"\ntask add \"second job\"\ndone \"ok\"\n"],
        Opts::default(),
    );
    s.brain.run("first job").await;
    let tasks = s.brain.tasks();
    let titles: Vec<String> = tasks.list(None).unwrap().into_iter().map(|t| t.title).collect();
    assert_eq!(titles, ["first job", "second job"]);
    assert_eq!(tasks.notes(None, 10).unwrap(), ["the button is blue"]);
}

#[tokio::test]
async fn done_with_low_step_done_is_unverified_in_dry_run() {
    let s = make(
        &["done \"searched\"\n"],
        Opts {
            decider: Some(fake(json!({"risk": 0, "step_done": 0.0}))),
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert_eq!((result.status, result.verified_p), (RunStatus::Unverified, Some(0.0)));
    let err = result.error.unwrap();
    assert!(err.contains("step_done p=0.00") && err.contains("dry-run"), "{err}");
    assert_eq!(s.provider.calls().len(), 1);
}

fn slow(answers: Value, ms: u64) -> Arc<dyn Decider> {
    Arc::new(FakeDecider {
        delay: Duration::from_millis(ms),
        ..FakeDecider::new(answers)
    })
}

#[tokio::test]
async fn early_step_done_ends_task_before_the_next_turn_acts() {
    let s = make(
        &["click 10 10\n", "click 20 20\ndone \"x\"\n"],
        Opts {
            decider: Some(slow(json!({"risk": 0, "step_done": 0.9}), 50)),
            cfg: BrainConfig {
                dry_run: false,
                app_response_timeout_s: 0.05,
                ..cfg()
            },
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert_eq!(
        (result.status, result.verified_p, result.turns),
        (RunStatus::Done, Some(0.9), 1)
    );
    assert!(result.summary.contains("step_done"));
    assert_eq!(s.provider.calls().len(), 2);
    assert_eq!(s.clicks(), 1);
    let cmds: Vec<&str> = result.timings.iter().map(|t| t.command.as_str()).collect();
    assert_eq!(cmds, ["click 10 10"]);
}

#[tokio::test]
async fn early_step_done_below_threshold_lets_the_turn_act() {
    let s = make(
        &["click 10 10\n", "click 20 20\ndone \"x\"\n"],
        Opts {
            decider: Some(slow(json!({"risk": 0, "step_done": 0.6}), 50)),
            cfg: BrainConfig {
                dry_run: false,
                app_response_timeout_s: 0.05,
                ..cfg()
            },
            moving: Some(usize::MAX),
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert_eq!(
        (result.status, result.turns, result.summary.as_str()),
        (RunStatus::Done, 2, "x")
    );
    assert_eq!(s.clicks(), 2);
}

#[tokio::test]
async fn early_step_done_is_off_in_dry_run_and_when_disabled() {
    for (dry, thr) in [(true, Some(0.8)), (false, None)] {
        let s = make(
            &["click 10 10\n", "done \"x\"\n"],
            Opts {
                cfg: BrainConfig {
                    dry_run: dry,
                    early_done_threshold: thr,
                    app_response_timeout_s: 0.05,
                    ..cfg()
                },
                ..Default::default()
            },
        );
        let result = s.brain.run("t").await;
        assert_eq!((result.turns, result.summary.as_str()), (2, "x"), "dry {dry}");
    }
}

fn meta_frame(w: u32, h: u32, meta: Value) -> ScreenFrame {
    let image = rustfall_llm::Frame {
        jpeg: Arc::new(vec![]),
        width: w,
        height: h,
    };
    let mut f = ScreenFrame::new(image, 0.0);
    f.meta = meta.as_object().cloned().unwrap_or_default();
    f
}

#[test]
fn small_changes_never_trigger_needs_replan() {
    let s = make(&["done \"x\"\n"], Opts::default());
    let b = &s.brain;
    assert!(b.small_change(&meta_frame(1000, 500, json!({"changed_rect": []})), None));
    assert!(b.small_change(&meta_frame(1000, 500, json!({"changed_rect": [0, 0, 50, 50]})), None));
    assert!(!b.small_change(&meta_frame(1000, 500, json!({"changed_rect": [0, 0, 400, 300]})), None));
    assert!(!b.small_change(&meta_frame(1000, 500, json!({})), None));
}

#[test]
fn a_new_window_is_never_a_small_change() {
    let s = make(&["done \"x\"\n"], Opts::default());
    let b = &s.brain;
    let base = meta_frame(1000, 500, json!({"windows": 1}));
    let rect = json!([10, 10, 40, 20]);
    assert!(b.small_change(
        &meta_frame(1000, 500, json!({"changed_rect": rect, "windows": 1})),
        Some(&base)
    ));
    assert!(!b.small_change(
        &meta_frame(1000, 500, json!({"changed_rect": rect, "windows": 2})),
        Some(&base)
    ));
    assert!(!b.small_change(
        &meta_frame(1000, 560, json!({"changed_rect": rect, "windows": 1})),
        Some(&base)
    ));
}

#[tokio::test]
async fn done_with_low_step_done_keeps_going_in_live_mode() {
    let s = make(
        &["done \"too early\"\n", "done \"really done\"\n"],
        Opts {
            decider: Some(fake(json!({"risk": 0, "step_done": 0.1}))),
            cfg: BrainConfig {
                max_turns: 2,
                dry_run: false,
                ..cfg()
            },
            ..Default::default()
        },
    );
    let result = s.brain.run("t").await;
    assert_eq!(s.provider.calls().len(), 2);
    assert!(s.contexts()[1].contains("not done yet"));
    assert_eq!(result.status, RunStatus::Unverified);
    assert!(result.error.unwrap().contains("no turns left"));
}

/// Fails step_done; answers everything else like FakeDecider.
struct NoStepDone(FakeDecider);

impl Decider for NoStepDone {
    fn name(&self) -> &str {
        "fake"
    }
    fn decide<'a>(&'a self, questions: &'a [Question], input: DecideInput<'a>) -> DecideFuture<'a> {
        if questions[0].name == "step_done" {
            return Box::pin(async {
                Err(DecideError::Failed {
                    kind: "TimeoutError".into(),
                    message: "offline test".into(),
                })
            });
        }
        self.0.decide(questions, input)
    }
}

#[tokio::test]
async fn step_done_timeout_does_not_report_success_or_repeat_an_action() {
    let s = make(
        &["click 10 10\ndone \"selected\"\n"],
        Opts {
            decider: Some(Arc::new(NoStepDone(FakeDecider::new(json!({"risk": 0}))))),
            cfg: BrainConfig {
                dry_run: false,
                app_response_timeout_s: 0.01,
                ..cfg()
            },
            moving: Some(usize::MAX),
            ..Default::default()
        },
    );
    let result = s.brain.run("select the row").await;
    assert_eq!((result.status, result.verified_p), (RunStatus::Unverified, None));
    assert_eq!(result.summary, "selected");
    assert!(result.error.unwrap().contains("step_done"));
    assert_eq!((s.provider.calls().len(), s.clicks()), (1, 1));
}

struct NoProbability;

impl Decider for NoProbability {
    fn name(&self) -> &str {
        "fake"
    }
    fn decide<'a>(&'a self, _q: &'a [Question], _i: DecideInput<'a>) -> DecideFuture<'a> {
        Box::pin(async { Ok(vec![Answer::new("step_done", Kind::Predicate, "fake")]) })
    }
}

#[tokio::test]
async fn missing_step_done_probability_is_unverified() {
    let s = make(
        &["done \"ready\"\n"],
        Opts {
            decider: Some(Arc::new(NoProbability)),
            cfg: BrainConfig {
                dry_run: false,
                ..cfg()
            },
            ..Default::default()
        },
    );
    let result = s.brain.run("check the label").await;
    assert_eq!((result.status, result.verified_p), (RunStatus::Unverified, None));
}

#[tokio::test]
async fn missing_verifier_preserves_dry_run_and_explicit_opt_out() {
    for c in [
        BrainConfig { dry_run: true, ..cfg() },
        BrainConfig {
            dry_run: false,
            verify_done: false,
            ..cfg()
        },
    ] {
        let mut s = make(
            &["done \"ready\"\n"],
            Opts {
                cfg: c,
                ..Default::default()
            },
        );
        s.brain.decider = None;
        let result = s.brain.run("check the label").await;
        assert_eq!((result.status, result.verified_p), (RunStatus::Done, None));
    }
}

#[tokio::test]
async fn a_question_to_the_user_ends_the_run_instead_of_asking_again() {
    let s = make(
        &["say \"Should I search YouTube or Google?\"\n"],
        Opts {
            cfg: BrainConfig {
                max_turns: 6,
                dry_run: false,
                app_response_timeout_s: 0.01,
                ..cfg()
            },
            ..Default::default()
        },
    );
    let result = s.brain.run("search for news").await;
    assert_eq!((result.status, result.turns), (RunStatus::Asked, 1));
    assert_eq!(result.summary, "Should I search YouTube or Google?");
    assert_eq!(s.provider.calls().len(), 1);
}

#[tokio::test]
async fn saying_while_acting_waiting_or_drawing_is_not_a_question() {
    for turn in [
        "say \"Opening Chrome\"\npress cmd+space\n",
        "say \"Waiting for the page\"\nwait 100\n",
        "circle 40 18 12\nsay \"This is the button\"\n",
    ] {
        let s = make(
            &[turn, "done \"ok\"\n"],
            Opts {
                cfg: BrainConfig {
                    dry_run: false,
                    app_response_timeout_s: 0.01,
                    early_done_threshold: None,
                    ..cfg()
                },
                ..Default::default()
            },
        );
        let result = s.brain.run("open chrome").await;
        assert_eq!((result.status, result.turns), (RunStatus::Done, 2), "{turn}");
    }
}

#[tokio::test]
async fn a_question_after_some_work_still_hands_over() {
    let s = make(
        &[
            "click 10 10\n",
            "note \"two results\"\nsay \"Which of the two results do you want?\"\n",
        ],
        live(None, BrainConfig::default()),
    );
    let result = s.brain.run("open the result").await;
    assert_eq!(
        (result.status, result.turns, s.provider.calls().len()),
        (RunStatus::Asked, 2, 2)
    );
}

#[tokio::test]
async fn the_same_actions_three_turns_running_stop_the_run() {
    let s = make(&["click 746 519\n"], live(None, BrainConfig::default()));
    let result = s.brain.run("open the video").await;
    assert_eq!((result.status, result.turns), (RunStatus::Stuck, 3));
    assert_eq!((s.provider.calls().len(), s.clicks()), (3, 2)); // the third copy never ran
    assert!(result.error.unwrap().contains("click 746 519"));
    assert!(s.contexts()[2].contains("exactly the same actions as last turn: click 746 519"));
}

#[tokio::test]
async fn doing_something_different_after_the_warning_continues() {
    let s = make(
        &[
            "click 746 519\n",
            "click 746 519\n",
            "click 100 200\n",
            "done \"opened\"\n",
        ],
        live(
            Some(fake(json!({"risk": 0, "step_done": 0.9}))),
            BrainConfig {
                early_done_threshold: None,
                ..Default::default()
            },
        ),
    );
    let result = s.brain.run("open the video").await;
    assert_eq!((result.status, result.turns, s.clicks()), (RunStatus::Done, 4, 3));
}

#[tokio::test]
async fn a_repeated_line_is_skipped_but_the_rest_of_the_turn_runs() {
    let s = make(
        &[
            "click 746 519\n",
            "click 746 519\n",
            "click 746 519\ntype \"cats\"\n",
            "done \"searched\"\n",
        ],
        live(
            Some(fake(json!({"risk": 0, "step_done": 0.9}))),
            BrainConfig {
                early_done_threshold: None,
                ..Default::default()
            },
        ),
    );
    let result = s.brain.run("search cats").await;
    assert_eq!((result.status, s.clicks()), (RunStatus::Done, 2));
    assert!(s.kinds().contains(&EventKind::Unicode));
    assert!(s.contexts()[3].contains("click 746 519 (skipped: the same action already ran"));
}

#[tokio::test]
async fn scrolling_or_clicking_that_moves_the_screen_is_not_stuck() {
    for line in ["scroll 640 400 0 500\n", "click 900 700\n"] {
        let mut o = live(
            None,
            BrainConfig {
                max_turns: 5,
                ..Default::default()
            },
        );
        o.cfg.max_turns = 5;
        o.moving = Some(usize::MAX);
        let s = make(&[line], o);
        let result = s.brain.run("finish the setup wizard").await;
        assert_eq!((result.status, result.turns), (RunStatus::MaxTurns, 5), "{line}");
        assert!(!s.contexts().iter().any(|c| c.contains("exactly the same actions")));
    }
}

#[tokio::test]
async fn the_same_click_stops_once_the_screen_stops_changing() {
    let mut o = live(None, BrainConfig::default());
    o.cfg.max_turns = 8;
    o.moving = Some(2); // the first two clicks turn a page, later ones do nothing
    let s = make(&["click 900 700\n"], o);
    let result = s.brain.run("finish the setup wizard").await;
    assert_eq!((result.status, result.turns, s.clicks()), (RunStatus::Stuck, 4, 3));
    let ctx = s.contexts();
    assert!(ctx[3].contains("exactly the same actions as last turn: click 900 700"));
    assert!(!ctx[..3].iter().any(|c| c.contains("exactly the same actions")));
}

#[tokio::test]
async fn scrolling_that_changes_nothing_is_stuck() {
    let s = make(&["scroll 640 400 0 500\n"], live(None, BrainConfig::default()));
    let result = s.brain.run("find the pricing table").await;
    assert_eq!((result.status, result.turns), (RunStatus::Stuck, 3));
}

#[tokio::test]
async fn press_return_with_no_screen_change_gives_actionable_feedback() {
    let s = make(
        &["press return\n", "done \"clicked submit\"\n"],
        Opts {
            cfg: BrainConfig {
                dry_run: false,
                app_response_timeout_s: 0.01,
                early_done_threshold: None,
                ..cfg()
            },
            confirmations: false,
            ..Default::default()
        },
    );
    let result = s.brain.run("submit the search form").await;
    assert_eq!((result.status, s.provider.calls().len()), (RunStatus::Done, 2));
    let ctx = &s.contexts()[1];
    assert!(
        ctx.contains("No visible screen change after press return") && ctx.contains("Submit button"),
        "{ctx}"
    );
}

#[tokio::test]
async fn no_change_feedback_sends_no_extra_frames() {
    let s = make(
        &["click 746 519\n", "click 100 200\n", "done \"opened\"\n"],
        live(
            Some(fake(json!({"risk": 0, "step_done": 0.9}))),
            BrainConfig {
                early_done_threshold: None,
                ..Default::default()
            },
        ),
    );
    let seq0 = s.ring.newest().unwrap().seq;
    let result = s.brain.run("open the video").await;
    assert_eq!((result.status, s.provider.calls().len()), (RunStatus::Done, 3));
    let ctx = s.contexts();
    assert!(ctx[1].contains("No visible screen change after click 746 519"));
    assert!(ctx[2].contains("No visible screen change after click 100 200"));
    let images: Vec<usize> = s.provider.calls().iter().map(|c| c.images.len()).collect();
    assert_eq!(images, [1, 1, 1]);
    assert_eq!(s.ring.newest().unwrap().seq, seq0);
}

#[tokio::test]
async fn an_action_that_changes_nothing_does_not_finish_the_run() {
    let s = make(
        &["click 746 519\ndone \"submitted\"\n", "done \"already submitted\"\n"],
        live(
            Some(fake(json!({"risk": 0, "step_done": 0.9}))),
            BrainConfig {
                early_done_threshold: None,
                ..Default::default()
            },
        ),
    );
    let result = s.brain.run("submit the form").await;
    assert_eq!(s.provider.calls().len(), 2);
    assert!(s.contexts()[1].contains("No visible screen change after click 746 519"));
    assert_eq!(
        (result.status, result.summary.as_str()),
        (RunStatus::Done, "already submitted")
    );
}

#[tokio::test]
async fn an_action_that_changes_nothing_does_not_finish_an_unverified_run() {
    let mut o = live(
        None,
        BrainConfig {
            early_done_threshold: None,
            verify_done: false,
            ..Default::default()
        },
    );
    o.cfg.max_turns = 2;
    let s = make(&["click 746 519\ndone \"submitted\"\n", "click 100 200\n"], o);
    let result = s.brain.run("submit the form").await;
    assert_ne!(result.status, RunStatus::Done);
    assert_eq!(s.provider.calls().len(), 2);
}

#[tokio::test]
async fn a_change_stamped_with_the_dispatch_time_still_counts_as_a_change() {
    let mut o = live(Some(fake(json!({"risk": 0, "step_done": 0.9}))), BrainConfig::default());
    o.moving = Some(usize::MAX);
    let s = make(&["click 746 519\ndone \"submitted\"\n"], o);
    let result = s.brain.run("submit the form").await;
    assert_eq!(
        (result.status, result.turns, s.provider.calls().len()),
        (RunStatus::Done, 1, 1)
    );
}

#[tokio::test]
async fn background_mode_refuses_system_shortcuts_and_skips_the_rest_of_the_turn() {
    let s = make(
        &["press cmd+space\ntype \"chrome\"\n", "done \"ok\"\n"],
        Opts {
            cfg: BrainConfig {
                background: true,
                platform: Some(crate::prompt::Platform::Macos),
                dry_run: false,
                app_response_timeout_s: 0.01,
                early_done_threshold: None,
                ..cfg()
            },
            ..Default::default()
        },
    );
    let result = s.brain.run("open chrome").await;
    assert!(s.backend.posted().is_empty());
    let ctx = &s.contexts()[1];
    assert!(ctx.contains("press cmd+space (refused: background mode)"), "{ctx}");
    assert!(
        ctx.contains("type \"chrome\" (skipped: an earlier line was refused)"),
        "{ctx}"
    );
    assert_eq!(result.status, RunStatus::Done);
}

#[tokio::test]
async fn a_refused_release_lets_go_where_the_button_went_down() {
    // The release is denied (risky), so the button is moved back to where it
    // went down and let go there, not over whatever the drag reached.
    struct RiskyRelease(FakeDecider);
    impl Decider for RiskyRelease {
        fn name(&self) -> &str {
            "fake"
        }
        fn decide<'a>(&'a self, q: &'a [Question], i: DecideInput<'a>) -> DecideFuture<'a> {
            let risky = i.text.contains("release mouse");
            Box::pin(async move {
                let mut a = self.0.decide(q, i).await?;
                if risky && let Some(r) = a.iter_mut().find(|a| a.name == "risk") {
                    r.score = Some(json!(4));
                }
                Ok(a)
            })
        }
    }
    let s = make(
        &[
            "move 100 100\nhold mouse\nmove 600 400\nrelease mouse\n",
            "done \"x\"\n",
        ],
        Opts {
            decider: Some(Arc::new(RiskyRelease(FakeDecider::new(
                json!({"risk": 0, "step_done": 0.9}),
            )))),
            cfg: BrainConfig {
                dry_run: false,
                app_response_timeout_s: 0.01,
                early_done_threshold: None,
                ..cfg()
            },
            live_gate: true,
            ..Default::default()
        },
    );
    let result = s.brain.run("drag").await;
    let posted = s.backend.posted();
    let up = posted
        .iter()
        .rposition(|e| e.kind == EventKind::MouseUp)
        .expect("let go");
    let before = &posted[up - 1];
    assert_eq!(before.kind, EventKind::MouseDrag);
    assert_eq!((before.x, before.y), (posted[0].x, posted[0].y), "{posted:?}");
    assert_eq!(result.status, RunStatus::Stopped);
    assert!(s.brain.executor.held().button.is_none());
}

#[test]
fn helpers_match_python() {
    let press = |keys: &[&str]| Command::new("press", json!({"keys": keys}).as_object().unwrap().clone(), "press", 0);
    assert!(global_shortcut(&press(&["cmd", "space"]), Platform::Macos));
    assert!(global_shortcut(&press(&["rightcmd", "space"]), Platform::Macos));
    assert!(!global_shortcut(&press(&["control", "space"]), Platform::Macos));
    assert!(global_shortcut(&press(&["option", "tab"]), Platform::Windows));
    assert!(!moves_focus(&press(&["shift"])));
    assert!(moves_focus(&press(&["shift", "tab"])));
    assert!(same_app("Chrome", "Google Chrome") && same_app("Docs", "Finder") && !same_app("Mail", "Safari"));
    assert!(same_app("Safari.app ", "safari"));
}

#[test]
fn keys_read_as_on_the_client_os() {
    use crate::commands::keys::{KeyHost, normalize_key};
    let mac = BrainConfig {
        platform: Some(Platform::Macos),
        ..BrainConfig::default()
    };
    let win = BrainConfig {
        platform: Some(Platform::Windows),
        ..BrainConfig::default()
    };
    assert_eq!(normalize_key("delete", mac.key_host()).as_deref(), Some("delete"));
    assert_eq!(
        normalize_key("delete", win.key_host()).as_deref(),
        Some("forwarddelete")
    );
    assert_eq!(BrainConfig::default().key_host(), KeyHost::local());
}

// ------------------------------------------------------------ pointer lane
/// Runs its lines through the brain's dispatch (tests/test_pointer.py).
struct ScriptedPointer {
    lines: Vec<&'static str>,
    calls: std::sync::Mutex<Vec<(String, bool)>>,
}

impl ScriptedPointer {
    fn new(lines: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            lines: lines.to_vec(),
            calls: std::sync::Mutex::new(Vec::new()),
        })
    }
}

impl crate::point::Pointer for ScriptedPointer {
    fn name(&self) -> &str {
        "scripted"
    }

    fn point<'a>(
        &'a self,
        instruction: &'a str,
        _frames: &'a dyn crate::screen::FrameSource,
        dispatch: &'a crate::point::Dispatch<'a>,
        _should_stop: &'a crate::point::ShouldStop<'a>,
        stop_after_press: bool,
    ) -> crate::point::PointFuture<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((instruction.to_string(), stop_after_press));
            for line in &self.lines {
                if !dispatch(line.to_string()).await {
                    return crate::point::PointResult::new("stopped", "command not run");
                }
            }
            crate::point::PointResult::new("done", "")
        })
    }
}

#[tokio::test]
async fn a_planner_point_line_runs_the_pointer_lines_through_the_gate() {
    let pointer = ScriptedPointer::new(&["move 150 100", "click 200 150"]);
    let mut s = make(&["point \"Click the Search button\"\ndone \"ok\"\n"], Opts::default());
    s.brain.pointer = Some(pointer.clone());
    let result = s.brain.run("search").await;
    assert_eq!(result.status, RunStatus::Done);
    // Dry-run: stop after the press.
    assert_eq!(
        *pointer.calls.lock().unwrap(),
        [("Click the Search button".to_string(), true)]
    );
    let gated: Vec<&str> = result.timings.iter().map(|t| t.command.as_str()).collect();
    assert_eq!(gated[..2], ["move 150 100  [point 1]", "click 200 150  [point 2]"]);
    assert!(
        result
            .timings
            .iter()
            .all(|t| matches!(t.verdict(), "allow" | "confirm"))
    );
    assert_eq!(
        s.kinds()[..4],
        [
            EventKind::MouseMove,
            EventKind::MouseMove,
            EventKind::MouseDown,
            EventKind::MouseUp
        ]
    );
    assert!(
        s.provider.calls()[0].messages[0]
            .content
            .contains("Pointer lane (available")
    );
}

#[tokio::test]
async fn point_without_a_pointer_feeds_back_and_runs_nothing() {
    let s = make(&["point \"Click OK\"\n", "done \"ok\"\n"], Opts::default());
    s.brain.run("t").await;
    assert!(s.backend.posted().is_empty());
    assert!(s.contexts()[1].contains("point is unavailable"), "{}", s.contexts()[1]);
    assert!(!s.provider.calls()[0].messages[0].content.contains("Pointer lane"));
}

#[tokio::test]
async fn pointer_lines_cannot_nest_a_point() {
    let pointer = ScriptedPointer::new(&["point \"again\""]);
    let mut s = make(&["point \"Click OK\"\ndone \"ok\"\n"], Opts::default());
    s.brain.pointer = Some(pointer.clone());
    s.brain.run("t").await;
    assert!(s.backend.posted().is_empty());
    assert_eq!(pointer.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_declined_point_line_stops_the_lines_after_it() {
    // tests/test_point_decline.py: the user declines a line inside the point.
    for after in ["press return", "click 640 400", "press tab", "type \"ok\""] {
        let pointer = ScriptedPointer::new(&["type \"delete all my files\""]);
        let script = format!("point \"the delete field\"\n{after}\ndone \"x\"\n");
        let mut s = make(
            &[&script],
            Opts {
                decider: Some(Arc::new(crate::decide::local::LocalDecider)),
                cfg: BrainConfig {
                    dry_run: false,
                    app_response_timeout_s: 0.01,
                    max_turns: 1,
                    ..cfg()
                },
                live_gate: true,
                ..Default::default()
            },
        );
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        s.brain.confirm = Some(Arc::new(move |cmd: Command, _| -> ConfirmFuture {
            log.lock().unwrap().push(cmd.raw.clone());
            Box::pin(async { false })
        }));
        s.brain.pointer = Some(pointer);
        let result = s.brain.run("clear it").await;
        assert_eq!(*asked.lock().unwrap(), ["type \"delete all my files\""], "{after}");
        assert!(s.backend.posted().is_empty(), "{after}: {:?}", s.kinds());
        assert_eq!(result.status, RunStatus::Stopped, "{after}");
    }
}

/// Regression: once needs_replan fired, replan_watch had finished, and the
/// turn polled it again ("`async fn` resumed after completion"), which
/// killed the run and left the task active. Only seen with a working
/// decider, e.g. Claude after the OpenAI-less fallback.
#[tokio::test]
async fn a_replan_mid_turn_ends_the_turn_and_the_run_goes_on() {
    let s = make(
        &["wait 100\nwait 100\nwait 100\n", "done \"ok\"\n"],
        Opts {
            delay: Duration::from_millis(60),
            ..live(
                Some(fake(json!({"risk": 0, "step_done": 0.9, "needs_replan": 0.9}))),
                BrainConfig {
                    replan_check: Some(true),
                    ..Default::default()
                },
            )
        },
    );
    let ring = s.ring.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let image = rustfall_llm::Frame {
            jpeg: Arc::new(vec![0xff, 0xd8, b'n', b'e', b'w']),
            width: 1280,
            height: 831,
        };
        // After turn 1's request, before its first action and turn 2.
        let mut f = ScreenFrame::new(image, 0.05);
        f.display = Some(DISPLAY);
        f.changed = true;
        ring.push(f, None);
    });
    let result = tokio::time::timeout(Duration::from_secs(10), s.brain.run("t"))
        .await
        .expect("the run finishes");
    assert_eq!(result.status, RunStatus::Done, "{:?}", result.error);
    assert!(s.contexts().iter().any(|c| c.contains("re-plan")), "{:?}", s.contexts());
}
