//! A Brain whose lines run on a remote client (`server/dispatch.py`
//! SessionBrain): every line gets a command id, the client sees the gate
//! start and finish, clocks go back as `clock.report`, and a refused line
//! either stops the task or, for refusals the planner can work around, goes
//! back to it as feedback.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::dispatch::Unit;
use super::{Assessment, Brain, mutating};
use crate::clock::ActionTiming;
use crate::commands::{Command, coord_verb, draw, element_ref_verb};
use crate::safety::gate::{Action, Verdict};
use crate::screen::ScreenFrame;

/// The session side of a wire brain. `emit` queues one event to the client
/// (in order, never blocking).
pub trait Wire: Send + Sync {
    /// The next command id (`c_000000000001`), now the session's current one.
    fn next_cmd_id(&self) -> String;
    /// The session's current command id.
    fn cmd_id(&self) -> String;
    /// The last command id sent in `computer.commands`.
    fn sent_cmd_id(&self) -> Option<String>;
    fn emit(&self, kind: &str, data: Value);
    /// dry-run, background, drive or guide.
    fn mode(&self) -> String;
    /// The focused element from the client's last report, when it counts.
    fn client_focus(&self) -> Option<Map<String, Value>>;
    /// The frontmost app the client last reported.
    fn frontmost_app(&self) -> Option<String>;
    /// The one app this session's input goes to, when it has one.
    fn target_app(&self) -> Option<String> {
        None
    }
    /// A line that may move keyboard focus just ran.
    fn focus_moved(&self);
    /// Send every task's state (`task.updated`).
    fn publish_tasks(&self);
}

/// Client refusals the planner can work around. Nothing was posted for any
/// of them, so another turn is safe. A safety denial, a failed post or
/// anything unknown still stops the task, and so does every refusal in Drive
/// mode, where the real pointer and keyboard are in play.
pub const RECOVERY_HINTS: &[(&str, &str)] = &[
    (
        "no_target_app",
        "no app is receiving input yet. Write open \"App name\" for the app you need, or click inside one of its \
         windows first; system-wide shortcuts such as Spotlight do not work here.",
    ),
    (
        "open_not_found",
        "no app or folder has that name on this computer. Use the exact app name, or do the job in an app that is \
         already open.",
    ),
    (
        "off_target_app",
        "this session is limited to one app, so another app or a folder cannot be opened. Do the task inside the \
         shared app, or tell the user with say what you need them to share.",
    ),
    (
        "element_disabled",
        "that element is disabled right now. Look at the screenshot for what must happen first.",
    ),
    (
        "off_target_element",
        "that element is not in the app you are working in. Use the elements listed this turn.",
    ),
];
/// Refusals in a row before the task stops.
pub const MAX_RECOVERIES: u32 = 2;

/// The planner hint for a client refusal it may recover from, else None.
pub fn recoverable(error: &str, mode: &str) -> Option<&'static str> {
    if mode != "background" && mode != "dry-run" {
        return None;
    }
    let code = crate::commands::text::py_strip(error.split(':').next().unwrap_or(""));
    RECOVERY_HINTS.iter().find(|(k, _)| *k == code).map(|(_, h)| *h)
}

/// Where a line acts, in frame pixels, with the frame's display: the centre
/// of an element, or a line's first point. None for lines without one.
pub fn target(cmd: &Command, frame: &ScreenFrame) -> Option<Value> {
    let display = frame.meta.get("display").cloned().unwrap_or(json!(0));
    let int = |m: &Map<String, Value>, k: &str| m.get(k).and_then(Value::as_i64).unwrap_or(0);
    if element_ref_verb(&cmd.verb) {
        let el = cmd.args.get("element").and_then(Value::as_object)?;
        return Some(json!({
            "x": int(el, "x") + int(el, "w").div_euclid(2),
            "y": int(el, "y") + int(el, "h").div_euclid(2),
            "display": display,
        }));
    }
    if !coord_verb(&cmd.verb) {
        return None;
    }
    let a = &cmd.args;
    let get = |k: &str, k1: &str| a.get(k).or_else(|| a.get(k1)).cloned().unwrap_or(Value::Null);
    Some(json!({"x": get("x", "x1"), "y": get("y", "y1"), "display": display}))
}

impl Brain {
    /// SessionBrain._dispatch: command id, gate events, client refusals.
    pub(crate) fn wire_dispatch<'a>(
        &'a self,
        w: Arc<dyn Wire>,
        cmd: Command,
        timing: ActionTiming,
        frame: Arc<ScreenFrame>,
        assessment: Assessment,
    ) -> Unit<'a> {
        Box::pin(self.wire_dispatch_inner(w, cmd, timing, frame, assessment))
    }

    async fn wire_dispatch_inner(
        &self,
        w: Arc<dyn Wire>,
        cmd: Command,
        timing: ActionTiming,
        frame: Arc<ScreenFrame>,
        assessment: Assessment,
    ) {
        let releasing = self.st().releasing;
        if self.stopped() && !releasing {
            self.not_run(&cmd);
            assessment.cancel();
            return;
        }
        let mut slot = Some(assessment);
        // Over a limit or not drawable on this client: no command id, the run goes on.
        let Some(timing) = self.refuses_draw(&cmd, timing, &mut slot) else {
            return;
        };
        let assessment = slot.unwrap_or(Assessment::None);
        let cmd_id = w.next_cmd_id();
        // Where the line will act, so the overlay can fly there while the
        // gate decides (feedback only: nothing is posted before the gate
        // allows it, and a denied or stopped line never reaches the client).
        let preview = if mutating(&cmd.verb) && cmd.verb != "copy" && w.mode() != "guide" {
            target(&cmd, &frame)
        } else {
            None
        };
        match &preview {
            Some(p) => w.emit(
                "computer.safety.started",
                json!({"cmd_id": cmd_id, "target": p, "frame_seq": frame.seq}),
            ),
            None => w.emit("computer.safety.started", json!({"cmd_id": cmd_id})),
        }
        let (id, fallback) = (timing.id, timing.clone());
        self.dispatch_inner(cmd.clone(), timing, frame.clone(), assessment)
            .await;
        if preview.is_some() && w.sent_cmd_id().as_deref() != Some(cmd_id.as_str()) {
            // It showed where it would act but never went out (blocked,
            // declined, stale target, repeat guard, stopped): the client
            // takes the overlay back instead of leaving it on that target.
            w.emit("computer.safety.finished", json!({"cmd_id": cmd_id, "withdrawn": true}));
        }
        let current = w.cmd_id();
        let t = {
            let mut ts = super::lock(&self.timings);
            match ts.iter_mut().rev().find(|t| t.id == id) {
                Some(t) => {
                    t.extra.insert("cmd_id".into(), json!(current));
                    t.clone()
                }
                None => {
                    let mut t = fallback;
                    t.extra.insert("cmd_id".into(), json!(current));
                    t
                }
            }
        };
        self.wire_report(&w, &t);
        if t.flag("repeat_skipped") {
            return; // The repeat guard skipped this line. A different action may follow.
        }
        let error = t.extra.get("error").and_then(Value::as_str).map(str::to_string);
        if error.is_some() && draw::ALL_DRAW_VERBS.contains(&cmd.verb.as_str()) {
            // A drawing the client could not show: the model gets the
            // feedback line, nothing was acted on, the run goes on.
            return;
        }
        if error.is_some() || t.verdict() == "deny" {
            {
                let mut st = self.st();
                st.done_summary = None;
                // A previous click may have succeeded. Its screen cannot verify the refused step.
                st.refused_turn = true;
            }
            self.interrupt("command rejected");
            let hint = error.as_deref().and_then(|e| recoverable(e, &w.mode()));
            if error.as_deref() == Some("stale_target") {
                if !self.wait_newer(frame.seq, Duration::from_secs(5)).await {
                    self.killswitch.trigger("no fresh frame");
                }
            } else if let Some(hint) = hint
                && self.recoveries.load(Ordering::SeqCst) < MAX_RECOVERIES
            {
                // The client refused the line and posted nothing: tell the
                // planner why and let it try another way on the next turn.
                self.recoveries.fetch_add(1, Ordering::SeqCst);
                let e = error.unwrap_or_default();
                let code = e.split(':').next().unwrap_or("");
                self.st()
                    .feedback
                    .push(format!("{} did not run ({code}): {hint}", cmd.raw));
            } else {
                // Say which line and why, so a stopped run's log shows whether
                // the person declined it, the safety check refused it, or the
                // app could not run it.
                let why = error.clone().unwrap_or_else(|| "denied".into());
                self.log("command_stopped", json!({"verb": cmd.verb, "why": why}));
                self.killswitch
                    .trigger(&format!("command failed or denied: {} ({why})", cmd.verb));
            }
        } else if cmd.verb == "note" {
            w.publish_tasks();
        } else if mutating(&cmd.verb) {
            self.recoveries.store(0, Ordering::SeqCst);
            if matches!(t.verdict(), "allow" | "confirm") && super::lock(&self.recording).is_some() {
                let hit = if crate::commands::coord_verb(&cmd.verb) {
                    let (x, y) = if cmd.verb == "drag" { ("x1", "y1") } else { ("x", "y") };
                    self.hit(cmd.int(x), cmd.int(y))
                } else {
                    None
                };
                if let Some(r) = super::lock(&self.recording).as_mut() {
                    r.acknowledge(&cmd, hit.as_ref());
                }
            }
        }
    }

    pub(crate) async fn wait_newer(&self, seq: u64, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.ring.newest().is_some_and(|f| f.seq > seq) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    /// The gate's verdict in command order, as the client sees it.
    pub(crate) fn wire_verdict(&self, cmd: &Command, v: &Verdict) {
        let Some(w) = &self.wire else { return };
        let v = self.gate.ordered_verdict(cmd, v.clone());
        let outcome = if v.action == Action::Deny {
            "block"
        } else {
            v.action.as_str()
        };
        w.emit(
            "computer.safety.finished",
            json!({"cmd_id": w.cmd_id(), "outcome": outcome, "risk": v.risk, "reason": v.reason}),
        );
    }

    fn wire_report(&self, w: &Arc<dyn Wire>, t: &ActionTiming) {
        let c = |name| t.clock(name);
        w.emit(
            "clock.report",
            json!({
                "cmd_id": t.extra.get("cmd_id").cloned().unwrap_or(Value::Null),
                "obs": c("observation"),
                "net": c("transport"),
                "inf": c("inference"),
                "line": c("line"),
                "disp": c("dispatch"),
                "app": c("app_response"),
                "fb": c("feedback"),
            }),
        );
    }

    /// Re-send clocks that gained an app response or feedback since.
    pub(crate) fn report_updates(&self) {
        let Some(w) = &self.wire else { return };
        let mut due = vec![];
        for t in super::lock(&self.timings).iter_mut() {
            if t.app_response_t.is_none() || !t.extra.contains_key("cmd_id") {
                continue;
            }
            let now = json!([t.app_response_t, t.feedback_t]);
            if t.extra.get("reported") != Some(&now) {
                t.extra.insert("reported".into(), now);
                due.push(t.clone());
            }
        }
        for t in &due {
            self.wire_report(w, t);
        }
    }

    /// The move back stalled: send `release mouse` without waiting for its
    /// acknowledgement. The client runs lines in order, so the button goes
    /// up after the move, where it went down.
    pub(crate) fn release_after_stalled_move(&self) {
        let (Some(w), Some(frame)) = (&self.wire, self.ring.newest()) else {
            return;
        };
        let cmd_id = w.next_cmd_id();
        w.emit(
            "computer.commands",
            json!({"cmds": [{
                "cmd_id": cmd_id,
                "line": "release mouse",
                "seq": frame.seq,
                "frame_seq": frame.seq,
                "mode": w.mode(),
            }]}),
        );
    }

    /// Run lines written by someone other than the planner (an MCP client,
    /// Insert, instant commands) through the gate and the client, in order,
    /// stopping at the first denied line. Returns what ran, as `confirmed`.
    pub async fn raw(&self, lines: &[String]) -> Result<Vec<String>, String> {
        let frame = self.ring.newest();
        let Some(frame) = frame.filter(|_| !lines.is_empty()) else {
            return Err("need a frame and at least one command".into());
        };
        let table = self
            .elements
            .as_ref()
            .and_then(|e| e.for_frame(frame.width(), frame.height()));
        let elements = table.as_deref().map(|t| t as &dyn crate::commands::Elements);
        let mut commands = vec![];
        for l in lines {
            match super::dispatch::line(l, &frame, self.cfg.key_host(), elements) {
                Some(c) if !l.contains('\n') && !l.contains('\r') => commands.push(c),
                _ => return Err("invalid command batch".into()),
            }
        }
        self.st().task = "Direct commands".into();
        for (i, cmd) in commands.into_iter().enumerate() {
            let now = self.clock.now();
            let mut t = self.timing(1, i as u32 + 1, &cmd.raw);
            (t.frame_t, t.request_t, t.headers_t, t.line_start_t, t.line_done_t) =
                (Some(frame.t), Some(now), Some(now), Some(now), Some(now));
            let id = t.id;
            self.dispatch(cmd, t, frame.clone(), Assessment::None).await;
            let last = self.last_timing_is(id);
            let denied = last.as_ref().is_some_and(|t| t.verdict() == "deny" && !t.flag("soft"));
            if self.is_interrupted() || denied {
                break;
            }
        }
        // MCP act, Live act and Insert end here, and the caller then goes
        // back to Listening: never leave the mouse button down.
        self.let_go_bounded("direct commands ended").await;
        Ok(self.confirmed())
    }
}
