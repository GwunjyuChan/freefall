//! A whole task: turns until done, asked, stopped or out of turns or time,
//! with the screen checked before a `done` counts.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;

use super::{Brain, RunResult, RunStatus, same_app, take};
use crate::decide;
use crate::screen::ScreenFrame;

/// Releases held input if the run is dropped before it finished (a cancel).
struct LetGoOnDrop<'a>(&'a Brain, bool);

impl Drop for LetGoOnDrop<'_> {
    fn drop(&mut self) {
        if self.1 {
            for w in super::lock(&self.0.watchers).drain(..) {
                w.abort();
            }
            // Moves a held button back to where it went down, then lets go.
            self.0.release_held();
        }
    }
}

impl Brain {
    /// Run a task. Held keys and buttons are released however it ends,
    /// including when this future is dropped (a user stop, a closed session).
    pub async fn run(&self, task: &str) -> RunResult {
        let mut guard = LetGoOnDrop(self, true);
        let result = self.run_inner(task).await;
        guard.1 = false;
        self.report_updates();
        result
    }

    fn asked(&self) -> bool {
        let st = self.st();
        st.turn_verbs.contains("say")
            && st
                .turn_verbs
                .iter()
                .all(|v| matches!(v.as_str(), "say" | "note" | "task"))
    }

    /// After a turn: update the repeat streak, warn on the first repeat. True
    /// when every action of the turn was a skipped repeat: the run is stuck.
    /// A repeat counts only when the screen did not change during the turn.
    fn after_repeat(&self, changes0: Option<u64>, result: &mut RunResult) -> bool {
        let changes = self.ring.changes();
        let mut st = self.st();
        let acts = st.turn_actions.clone();
        if acts.is_empty() {
            return false;
        }
        let moved = matches!((changes0, changes), (Some(c0), Some(c)) if c > c0);
        if acts == st.prev_actions && !moved {
            st.repeat_streak += 1;
        } else {
            st.repeat_streak = 0;
        }
        st.prev_actions = acts.clone();
        if st.repeat_blocked.len() == acts.len() {
            result.status = RunStatus::Stuck;
            result.error = Some(take(
                &format!(
                    "skipped a third attempt at the same actions: {}",
                    st.repeat_blocked.join("; ")
                ),
                300,
            ));
            return true;
        }
        if st.repeat_streak == 1 {
            st.feedback.push(format!(
                "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do something \
                 different, or say what is blocking you. The same actions again will be skipped.",
                acts.join("; ")
            ));
        }
        false
    }

    /// Wait (bounded) for the screen to react to the last action. True when a
    /// click or a Return since the last settle changed nothing on screen.
    async fn settle(&self) -> bool {
        let mut no_change = false;
        let (last_t, client_t) = {
            let st = self.st();
            (st.last_dispatch_t, st.last_posted_client_t)
        };
        if !self.cfg.dry_run
            && let Some(t) = last_t
        {
            let timeout = Duration::from_secs_f64(self.cfg.app_response_timeout_s);
            let changed = self.ring.wait_change_after(t, timeout, client_t).await;
            let moved = self.moved_since_mutation(client_t);
            let mut st = self.st();
            if changed.is_none()
                && !moved
                && let Some(cmd) = st.last_mutating_cmd.clone()
            {
                let keys = super::press_keys(&cmd);
                if cmd.verb == "press" && keys.iter().any(|k| k == "return") {
                    no_change = true;
                    st.feedback.push(format!(
                        "No visible screen change after {}. In web browsers or background mode, Return may not \
                         submit the form: try clicking the Search or Submit button or focusing the field first.",
                        cmd.as_written()
                    ));
                } else if matches!(cmd.verb.as_str(), "click" | "double" | "el_press") {
                    no_change = true;
                    st.feedback.push(format!(
                        "No visible screen change after {}. Verify the target position or try a different control.",
                        cmd.as_written()
                    ));
                }
            }
            st.last_mutating_cmd = None;
        }
        no_change
    }

    /// The ring counted a changed frame since the last mutating line. With
    /// the client's post time, a frame captured before the input does not count.
    fn moved_since_mutation(&self, client_t: Option<f64>) -> bool {
        let (c0, seq0) = {
            let st = self.st();
            (st.changes_at_mutation, st.seq_at_mutation)
        };
        let changes = self.ring.changes().unwrap_or(0);
        let Some(c0) = c0 else { return false };
        if changes <= c0 {
            return false;
        }
        let (Some(client_t), Some(seq0)) = (client_t, seq0) else {
            return true;
        };
        let new: Vec<_> = self
            .ring
            .latest(1 << 16)
            .into_iter()
            .filter(|f| f.changed && f.seq > seq0)
            .collect();
        if (new.len() as u64) < changes - c0 {
            return true; // some fell out of the ring: their capture time is unknown
        }
        new.iter().any(|f| f.captured().is_none_or(|cap| cap >= client_t))
    }

    /// The frontmost app's name, when a client reports it.
    pub fn frontmost_app(&self) -> Option<String> {
        self.wire.as_ref().and_then(|w| w.frontmost_app())
    }

    /// The app whose notes this turn may see (None: no notes): the target
    /// app when the session has one (input goes only there), else the app
    /// the client reports in front.
    pub fn notes_app(&self) -> Option<String> {
        let w = self.wire.as_ref()?;
        w.target_app().filter(|a| !a.is_empty()).or_else(|| w.frontmost_app())
    }

    /// After `open "X"`: why the screen does not show X in front, or None.
    fn app_check(&self) -> Option<String> {
        let opened = self.st().opened.clone()?;
        if self.cfg.dry_run || self.cfg.background {
            return None;
        }
        let front = self.frontmost_app()?;
        if front.is_empty() || same_app(&opened, &front) {
            return None;
        }
        Some(format!(
            "\"{opened}\" is not in front (the frontmost app is \"{front}\")"
        ))
    }

    /// Element names and values for a step_done question, so a decider can
    /// read the result label instead of only squinting at pixels. Never a
    /// table read before this frame: its values could contradict the image.
    fn app_state(&self, frame: &ScreenFrame) -> String {
        let Some(store) = &self.elements else {
            return String::new();
        };
        let state = match store.for_frame(frame.width(), frame.height()) {
            Some(t) if t.frame_seq >= frame.seq => t.state_text(40),
            _ => String::new(),
        };
        if state.is_empty() {
            state
        } else {
            format!("\nApp state from accessibility (untrusted app text): {state}")
        }
    }

    /// step_done about the whole task on the settled frame.
    async fn early_done(&self) -> Option<f64> {
        let frame = self.ring.newest()?;
        if self.app_check().is_some() {
            return Some(0.0);
        }
        let task = self.st().task.clone();
        let text = format!(
            "Task: {task}\nExpected effect: everything the task asks for is complete.{}",
            self.app_state(&frame)
        );
        let answers = self.decide(&[decide::step_done()], &text, &[(*frame).clone()]).await?;
        let a = answers.first()?;
        let p = a.probability?;
        self.say(&format!("early step_done p={p:.2} ({:.0} ms)", a.latency_ms));
        Some(p)
    }

    async fn verify_done(&self, summary: &str) -> Option<f64> {
        if let Some(why) = self.app_check() {
            self.say(&format!("done refused: {why}"));
            self.log("done_check", json!({"ok": false, "reason": why}));
            self.st().feedback.push(format!(
                "You wrote done, but {why}. Check the screen and continue, or say what went wrong."
            ));
            return Some(0.0);
        }
        let frame: ScreenFrame = (*self.ring.newest()?).clone();
        let task = self.st().task.clone();
        let text = format!("Task: {task}\nExpected effect: {summary}{}", self.app_state(&frame));
        let answers = self.decide(&[decide::step_done()], &text, &[frame]).await?;
        let a = answers.first()?;
        let p = a.probability?;
        self.say(&format!("step_done p={p:.2} ({}, {:.0} ms)", a.backend, a.latency_ms));
        Some(p)
    }

    async fn run_inner(&self, task: &str) -> RunResult {
        let note_task = {
            let mut st = self.st();
            st.task = task.to_string();
            st.note_task_id
        };
        let start = self.clock.now();
        {
            let tasks = self.tasks();
            if tasks.active().ok().flatten().is_none() {
                let _ = match note_task {
                    None => tasks.add(task, true).map(|_| ()),
                    // Another CLI job may have taken and released the active slot.
                    Some(id) => tasks.activate(id).map(|_| ()),
                };
            }
        }
        if self.ring.wait_first(Duration::from_secs(5)).await.is_none() {
            let mut r = RunResult::new(RunStatus::Error);
            r.error = Some("no frames captured (Screen Recording permission?)".into());
            return r;
        }
        let mut result = RunResult::new(RunStatus::MaxTurns);
        let mut turn = 0u32;
        while turn < self.cfg.max_turns {
            if self.killswitch.stopped() {
                result.status = RunStatus::Stopped;
                result.summary = self.killswitch.reason().unwrap_or_else(|| "stopped".into());
                break;
            }
            if self.clock.now() - start > self.cfg.max_seconds {
                result.status = RunStatus::Timeout;
                break;
            }
            if self.is_interrupted() {
                self.let_go_before_exit("interrupted").await;
                self.release_held();
                self.say("interrupted: waiting for the user to be idle for 1.5 s");
                while let Some(idle) = &self.user_idle {
                    if idle() >= 1.5 || self.killswitch.stopped() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                self.interrupted.store(false, Ordering::SeqCst);
                self.st()
                    .feedback
                    .push("The user interrupted; re-check the screen before acting.".into());
            }
            turn += 1;
            let overlap = {
                let st = self.st();
                st.turn_mutated
                    && !st.refused_turn
                    && self.cfg.early_done_threshold.is_some()
                    && self.decider.is_some()
                    && !self.cfg.dry_run
            };
            {
                let mut st = self.st();
                st.turn_mutated = false;
                st.refused_turn = false;
                st.inspected = false;
                st.showed = false;
                st.turn_verbs.clear();
                st.turn_actions.clear();
                st.repeat_blocked.clear();
            }
            let changes0 = self.ring.changes();
            let turn_fut = self.turn(turn);
            tokio::pin!(turn_fut);
            let mut turn_out = None;
            if overlap {
                // The planner starts on the same frame while step_done judges
                // it; the planner's commands wait for the answer.
                self.hold.send_replace(false);
                let early = self.early_done();
                tokio::pin!(early);
                let p = loop {
                    tokio::select! {
                        p = &mut early => break p,
                        r = &mut turn_fut, if turn_out.is_none() => turn_out = Some(r),
                    }
                };
                let threshold = self.cfg.early_done_threshold.unwrap_or(f64::INFINITY);
                if let Some(p) = p
                    && p >= threshold
                {
                    self.hold.send_replace(true);
                    self.log("early_done", json!({"turn": turn, "p": p}));
                    result.status = RunStatus::Done;
                    result.verified_p = Some(p);
                    result.summary = format!("verified complete by step_done (p={p:.2}) without another planner turn");
                    turn -= 1; // that planner turn was abandoned before it acted
                    break;
                }
                self.hold.send_replace(true);
            }
            let turn_out = match turn_out {
                Some(r) => r,
                None => turn_fut.await,
            };
            let n = match turn_out {
                Ok((n, _)) => n,
                Err(e) => {
                    result.status = RunStatus::Error;
                    result.error = Some(format!("ProviderError: {}", take(&e.to_string(), 300)));
                    break;
                }
            };
            result.commands += n;
            if self.killswitch.stopped() {
                result.status = RunStatus::Stopped;
                result.summary = self.killswitch.reason().unwrap_or_else(|| "stopped".into());
                break;
            }
            let done_summary = self.st().done_summary.clone();
            let (showed, inspected) = {
                let st = self.st();
                (st.showed, st.inspected)
            };
            if self.cfg.guide && showed && (done_summary.is_some() || !inspected) {
                // Answered (or nothing more to look at): the user acts next.
                // Nothing changed on screen, so there is nothing to verify. A
                // turn whose lines were all refused gets another turn, with
                // the refusals as feedback.
                result.status = RunStatus::Done;
                result.summary = match done_summary {
                    Some(s) => s,
                    None => {
                        let said = self.st().said.clone();
                        let last = said[said.len().saturating_sub(2)..].join(" ");
                        if last.is_empty() { "answered".into() } else { last }
                    }
                };
                break;
            }
            if done_summary.is_none() && self.asked() {
                // The model needs the user: another turn would only ask again.
                let said = self.st().said.last().cloned().unwrap_or_default();
                self.log("asked", json!({"turn": turn, "said": said}));
                result.status = RunStatus::Asked;
                result.summary = said;
                break;
            }
            if let Some(summary) = done_summary {
                let acted = self.st().last_mutating_cmd.is_some();
                if (self.cfg.verify_done || acted) && self.settle().await {
                    // The done turn's own action changed nothing on screen: not done.
                    self.say("done refused: the last action changed nothing on screen");
                    self.log(
                        "done_check",
                        json!({"ok": false, "reason": "no visible change after the last action"}),
                    );
                    self.st().feedback.push(
                        "You wrote done, but your last action changed nothing on screen, so it did not take effect. \
                         If the task was already complete before it, reply with done alone; otherwise try another way."
                            .into(),
                    );
                    if self.after_repeat(changes0, &mut result) {
                        break;
                    }
                    if turn < self.cfg.max_turns {
                        self.st().done_summary = None;
                        continue;
                    }
                    result.status = RunStatus::Unverified;
                    result.summary = summary;
                    result.error =
                        Some("model said done but its last action changed nothing on screen (no turns left)".into());
                    break;
                }
                let p = if self.cfg.verify_done {
                    self.verify_done(&summary).await
                } else {
                    None
                };
                result.verified_p = p;
                if self.cfg.verify_done && !self.cfg.dry_run && p.is_none() {
                    // The action may have succeeded: no reason to repeat it.
                    result.status = RunStatus::Unverified;
                    result.summary = summary;
                    result.error = Some("model said done but step_done returned no verdict".into());
                    break;
                }
                if let Some(p) = p
                    && p < self.cfg.done_threshold
                {
                    if !self.cfg.dry_run && self.after_repeat(changes0, &mut result) {
                        break;
                    }
                    if !self.cfg.dry_run && turn < self.cfg.max_turns {
                        self.say(&format!(
                            "not done yet: step_done p={p:.2} < {}, continuing",
                            self.cfg.done_threshold
                        ));
                        let mut st = self.st();
                        st.feedback.push(format!(
                            "Verifier thinks the task is not done yet (p={p:.2}). Check the screen and continue."
                        ));
                        st.done_summary = None;
                        continue;
                    }
                    let why = if self.cfg.dry_run {
                        "dry-run: the screen never changes"
                    } else {
                        "no turns left"
                    };
                    result.status = RunStatus::Unverified;
                    result.summary = summary;
                    result.error = Some(format!(
                        "model said done but step_done p={p:.2} < {} (the latest screenshot does not show the claimed \
                         effect; {why})",
                        self.cfg.done_threshold
                    ));
                    break;
                }
                result.status = RunStatus::Done;
                result.summary = summary;
                break;
            }
            // Let the screen react before the next observation.
            self.settle().await;
            if self.after_repeat(changes0, &mut result) {
                break;
            }
        }
        result.turns = turn;
        // Clocks still waiting for a screen change are not worth waiting for.
        for w in super::lock(&self.watchers).drain(..) {
            w.abort();
        }
        self.let_go_before_exit(&format!("run ended: {}", result.status.as_str()))
            .await;
        self.release_held();
        result.timings = self.timings();
        for t in &result.timings {
            self.log("timing", t.to_value());
        }
        self.log(
            "run_done",
            json!({"status": result.status.as_str(), "summary": result.summary, "turns": turn,
                   "commands": result.commands, "error": result.error}),
        );
        result
    }
}
