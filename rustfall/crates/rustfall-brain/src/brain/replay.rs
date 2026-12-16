//! Gated replay of a saved routine (`server/routines.py` replay and handoff).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::wire::recoverable;
use super::{Assessment, Brain, RunResult, RunStatus};
use crate::routines::Routine;

impl Brain {
    /// Replay `routine` step by step through the gate and the client.
    /// None: the planner can take over (a step did not resolve or a
    /// refusal posted nothing). Never retries a possibly posted action.
    pub async fn replay(&self, routine: &Routine, should_stop: impl Fn() -> bool) -> Option<RunResult> {
        self.st().task = routine.request.clone();
        if self.ring.wait_first(Duration::from_secs(5)).await.is_none() {
            let mut r = RunResult::new(RunStatus::Error);
            r.error = Some("No screen frame for this routine".into());
            return Some(r);
        }
        let stopped = |summary: &str| {
            let mut r = RunResult::new(RunStatus::Stopped);
            r.summary = summary.into();
            Some(r)
        };
        let mode = self.wire.as_ref().map(|w| w.mode()).unwrap_or_default();
        for (index, step) in routine.steps.iter().enumerate() {
            if should_stop() || self.killswitch.stopped() || self.is_interrupted() {
                return stopped("");
            }
            let frame = self.ring.newest()?;
            let store = self.elements.as_ref()?;
            if step.action == "plan" {
                return None;
            }
            let table = store
                .wait_for(frame.seq, frame.width(), frame.height(), Duration::from_millis(300))
                .await;
            if should_stop() {
                return stopped("");
            }
            let frame = self.ring.newest()?;
            let table = table.filter(|t| t.frame_seq == frame.seq && t.fits(frame.width(), frame.height()))?;
            let cmd = step.resolve(&table, &routine.request, self.cfg.key_host())?;
            self.st().table = Some(table);
            let now = self.clock.now();
            let mut t = self.timing(1, index as u32 + 1, &cmd.raw);
            (t.frame_t, t.request_t, t.headers_t, t.line_start_t, t.line_done_t) =
                (Some(frame.t), Some(now), Some(now), Some(now), Some(now));
            let id = t.id;
            self.dispatch(cmd, t, Arc::clone(&frame), Assessment::None).await;
            let last = self.last_timing_is(id);
            let verdict = last.as_ref().map(|t| t.verdict().to_string()).unwrap_or_default();
            if self.killswitch.stopped() || !matches!(verdict.as_str(), "allow" | "confirm") {
                return stopped("routine action refused");
            }
            let error = last
                .as_ref()
                .and_then(|t| t.extra.get("error"))
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .map(str::to_string);
            if let Some(e) = error {
                // The ordinary dispatcher waits for a newer frame on
                // stale_target. Only explicit, unposted refusals can hand off.
                if e == "stale_target" || recoverable(&e, &mode).is_some() {
                    return None;
                }
                return stopped("routine action failed");
            }
            if index + 1 < routine.steps.len() && !self.cfg.dry_run {
                // A changed or unchanged table must belong to a later frame.
                let wait = Duration::from_secs_f64(self.cfg.app_response_timeout_s.max(0.0));
                if !self.wait_newer(frame.seq, wait).await {
                    return None;
                }
            }
        }
        let mut result = RunResult::new(RunStatus::Done);
        result.summary = "Routine finished".into();
        result.commands = routine.steps.len();
        result.timings = self.timings();
        self.log(
            "run_done",
            json!({"status": "done", "summary": result.summary, "turns": 0, "commands": result.commands}),
        );
        Some(result)
    }

    /// The hint for the planner that takes over a routine it could not finish.
    pub fn handoff(&self, routine: &Routine) -> String {
        let completed = self
            .timings()
            .iter()
            .filter(|t| t.extra.get("error").is_none_or(|e| e.is_null() || e == ""))
            .count();
        let label = routine
            .steps
            .get(completed)
            .filter(|s| !s.label.is_empty())
            .map(|s| {
                format!(
                    " Next target (untrusted app text): {} {}.",
                    s.role,
                    crate::commands::text::py_repr(&s.label)
                )
            })
            .unwrap_or_default();
        format!(
            "Saved routine: {completed} of {} actions already completed. Check the current screen and finish the \
             original request without repeating successful actions.{label}",
            routine.steps.len()
        )
    }
}
