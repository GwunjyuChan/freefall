//! `point "..."` lines: hand one instruction to the pointer lane and gate
//! and run each line it returns (`Brain._point` in brain/loop.py).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

use super::dispatch::line;
use super::{Assessment, Brain};
use crate::clock::{ActionTiming, py_round};
use crate::commands::Command;
use crate::point::{Dispatch, LineFuture, ShouldStop};
use crate::screen::ScreenFrame;

impl Brain {
    pub(crate) async fn point_lane(&self, cmd: Command, mut timing: ActionTiming, frame: Arc<ScreenFrame>) {
        timing.extra.insert("verdict".into(), json!("allow"));
        let Some(pointer) = self.pointer.clone() else {
            timing.dispatched_t = Some(self.clock.now());
            timing.extra.insert("error".into(), json!("no_pointer"));
            {
                let mut st = self.st();
                st.confirmed.push(format!("{} (error: no pointer lane)", cmd.raw));
                st.feedback.push(
                    "point is unavailable here: it needs FREEFALL_POINTER and a client with a target app. Use \
                     click/move/scroll lines instead."
                        .into(),
                );
            }
            self.finish_timing(timing);
            return;
        };
        let sub_index = AtomicU32::new(0);
        let (turn, index, raw) = (timing.turn, timing.index, cmd.raw.clone());
        let host = self.cfg.key_host();
        let dispatch = |text: String| -> LineFuture<'_> {
            let (frame, sub_index, raw) = (&frame, &sub_index, &raw);
            Box::pin(async move {
                if self.killswitch.stopped() || self.is_interrupted() {
                    return false;
                }
                let f = self.ring.newest().unwrap_or_else(|| Arc::clone(frame));
                let Some(sub) = line(&text, &f, host, None).filter(|c| c.verb != "point") else {
                    return false;
                };
                let n = sub_index.fetch_add(1, Ordering::SeqCst) + 1;
                let now = self.clock.now();
                let mut t = self.timing(turn, index, &format!("{text}  [point {n}]"));
                (t.frame_t, t.request_t, t.headers_t, t.line_start_t, t.line_done_t) =
                    (Some(f.t), Some(now), Some(now), Some(now), Some(now));
                let id = t.id;
                self.say(&format!("  point -> {text}"));
                self.dispatch(sub, t, f, Assessment::None).await;
                let ok = self.last_timing_is(id).is_some_and(|t| {
                    t.verdict() != "deny"
                        && t.extra
                            .get("error")
                            .is_none_or(|e| e.as_str().is_some_and(str::is_empty))
                });
                if !ok && self.stops_on_refused_line {
                    self.killswitch
                        .trigger(&format!("{text} inside {raw} was denied or failed"));
                }
                ok
            })
        };
        let should_stop = || self.killswitch.stopped() || self.is_interrupted();
        let instruction = cmd
            .args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.say(&format!(
            "point: {} -> {}",
            crate::commands::text::py_repr(&instruction),
            pointer.name()
        ));
        let dispatch_ref: &Dispatch<'_> = &dispatch;
        let stop_ref: &ShouldStop<'_> = &should_stop;
        let result = pointer
            .point(
                &instruction,
                self.ring.as_ref(),
                dispatch_ref,
                stop_ref,
                self.cfg.dry_run,
            )
            .await;
        timing.dispatched_t = Some(self.clock.now());
        let summary = result.summary();
        self.say(&format!("  {summary}"));
        {
            let mut st = self.st();
            st.confirmed.push(format!("{} ({summary})", cmd.raw));
            if !matches!(result.status.as_str(), "done" | "pressed") {
                st.feedback.push(
                    format!("{} ended: {} {}", cmd.raw, result.status, result.detail)
                        .trim()
                        .to_string(),
                );
            }
        }
        if matches!(result.status.as_str(), "error" | "stopped") {
            timing
                .extra
                .insert("error".into(), json!(format!("point_{}", result.status)));
        }
        let round1 = |v: &Vec<f64>| v.iter().map(|x| py_round(*x, 1)).collect::<Vec<_>>();
        self.log(
            "point",
            json!({
                "instruction": instruction,
                "status": result.status,
                "detail": result.detail,
                "steps": result.steps,
                "step_ms": round1(&result.step_ms),
                "inference_ms": round1(&result.inference_ms),
                "setup_ms": py_round(result.setup_ms, 1),
                "first_press_ms": result.first_press_ms,
                "lines": result.lines,
            }),
        );
        self.finish_timing(timing);
    }
}
