//! One planner turn: stream the model, queue each complete line, dispatch
//! the queue in order while the model keeps writing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rustfall_llm::{Message, ProviderError, Request, StreamEvent};
use serde_json::json;
use tokio::sync::mpsc;

use super::{Assessment, Brain, mutating, take};
use crate::clock::{ActionTiming, py_round};
use crate::commands::text::py_repr;
use crate::commands::{Command, Elements, LineParser, Parsed};
use crate::decide;
use crate::elements::MAX_ELEMENTS;
use crate::prompt::{PromptOptions, TurnContext, build_context, system_prompt};
use crate::screen::ScreenFrame;

type Item = (Command, ActionTiming, Assessment);

struct ReadOut {
    n_cmds: usize,
    stopped: bool,
    text: String,
    usage: (Option<u64>, Option<u64>),
    first_token: Option<Instant>,
    prose: Vec<String>,
}

impl Brain {
    /// Run one planner turn. Returns (commands, stopped early).
    pub(crate) async fn turn(&self, turn: u32) -> Result<(usize, bool), ProviderError> {
        let out = self.turn_inner(turn).await;
        self.report_updates();
        out
    }

    async fn turn_inner(&self, turn: u32) -> Result<(usize, bool), ProviderError> {
        let frames = self.ring.latest(self.cfg.frames_per_turn.max(1));
        let Some(frame) = frames.last().cloned() else {
            return Err(ProviderError::Failed("no frame to plan on".into()));
        };
        let gate_held = self.gate.held();
        // The element table read for this frame (the client sends it just
        // after the frame); none when the client sends no tables or its
        // newest one is for another frame size.
        let table = match &self.elements {
            Some(store) => {
                store
                    .wait_for(frame.seq, frame.width(), frame.height(), Duration::from_millis(300))
                    .await
            }
            None => None,
        };
        // An empty table counts as none for the model (Python's `bool(table)`).
        let shown = table.clone().filter(|t| !t.is_empty());
        let element_lines = shown
            .as_ref()
            .map(|t| t.lines(self.space, MAX_ELEMENTS))
            .unwrap_or_default();
        {
            let mut st = self.st();
            st.table = table.clone();
            st.draw_budget.new_turn();
            // A new turn: the lines that moved focus have run.
            st.client_stale = false;
            st.planned_held = gate_held;
        }
        let request_t = self.clock.now();
        let obs_t = frame.t.max(frame.verified_t().unwrap_or(frame.t));
        // Feedback clock: this request includes the frames that showed earlier effects.
        for t in super::lock(&self.timings).iter_mut() {
            let seq = t.extra.get("app_frame_seq").and_then(|v| v.as_u64()).unwrap_or(1 << 30);
            if t.app_response_t.is_some() && t.feedback_t.is_none() && seq <= frame.seq {
                t.feedback_t = Some(request_t);
            }
        }
        let cursor_px = self.cursor_px(&frame);
        let (tasks_summary, notes) = {
            let note_task = self.st().note_task_id;
            let tasks = self.tasks();
            let a = match note_task {
                Some(id) => tasks.get(id).ok().flatten(),
                None => tasks.active().ok().flatten(),
            };
            let notes = match a {
                Some(a) if a.status != "done" => tasks.notes(Some(a.id), 10).unwrap_or_default(),
                _ => vec![],
            };
            (tasks.summary().unwrap_or_default(), notes)
        };
        let held = self.executor.held().describe();
        // Read before the state lock: the notes file is the user's, on disk.
        let app_notes = self
            .app_notes
            .as_ref()
            .and_then(|n| n.for_app(self.notes_app().as_deref()));
        let (context, logged, images) = {
            let mut st = self.st();
            if !st.extra_images.is_empty() {
                let zooms: Vec<String> = st
                    .extra_images
                    .iter()
                    .enumerate()
                    .map(|(i, c)| format!("Image {} shows {}", i + frames.len() + 1, c.label))
                    .collect();
                let line = format!(
                    "Use image {} for screen coordinates. Zooms from the previous turn use pixel bounds (left, top, \
                     right, bottom). {}.",
                    frames.len(),
                    zooms.join(". ")
                );
                st.feedback.push(line);
            }
            let public: Vec<String> = st
                .hints
                .iter()
                .filter(|h| !st.private_hints.contains(h))
                .cloned()
                .collect();
            let base = TurnContext {
                t: frame.t,
                display: frame.display,
                turn,
                max_turns: self.cfg.max_turns,
                held: &held,
                confirmed: &st.confirmed,
                feedback: &st.feedback,
                tasks_summary: &tasks_summary,
                notes: &notes,
                transcript: &st.transcript,
                cursor_px,
                hints: &st.hints,
                dry_run: self.cfg.dry_run,
                elements: &element_lines,
                elements_truncated: shown.as_ref().is_some_and(|t| t.truncated),
                guide: self.cfg.guide,
                app_notes: app_notes.as_ref(),
                ..TurnContext::new(&st.task, frame.width(), frame.height(), self.space)
            };
            let context = build_context(&base);
            // Private hints (the user's memory) and per-app notes reach the
            // model but never the run log.
            let logged = build_context(&TurnContext {
                hints: &public,
                app_notes: None,
                ..base
            });
            st.feedback.clear();
            let mut images: Vec<rustfall_llm::Frame> = frames.iter().map(|f| f.image.clone()).collect();
            images.extend(st.extra_images.drain(..).map(|f| f.image));
            (context, logged, images)
        };
        let prompt = system_prompt(&PromptOptions {
            space: self.space,
            platform: self.cfg.platform(),
            language: self.cfg.language.clone(),
            app_client: self.cfg.app_client,
            draw: self.cfg.draw,
            elements: shown.is_some(),
            guide: self.cfg.guide,
            pointer: self.pointer.is_some() && !self.cfg.guide,
            draw_visible: self.cfg.draw_visible,
        })
        .map_err(ProviderError::Config)?;
        self.say(&format!(
            "turn {turn}: frame #{} age {:.0} ms, {}x{}, {} KB -> {}",
            frame.seq,
            1000.0 * (request_t - obs_t),
            frame.width(),
            frame.height(),
            frame.image.jpeg.len() / 1024,
            self.provider.name()
        ));
        self.log(
            "turn",
            json!({"turn": turn, "frame_seq": frame.seq, "frame_t": frame.t, "request_t": request_t,
                   "context": logged, "elements": table.as_ref().map_or(0, |t| t.len())}),
        );
        let request = Request {
            messages: vec![Message::system(prompt), Message::user(context)],
            images: if self.provider.supports_images() {
                images
            } else {
                vec![]
            },
            max_tokens: self.cfg.max_tokens,
        };
        let (w, h) = (i64::from(frame.width()), i64::from(frame.height()));
        let mut parser = LineParser::new(
            Some(w),
            Some(h),
            self.space,
            shown.as_deref().map(|t| t as &dyn Elements),
            self.cfg.key_host(),
        )
        .map_err(ProviderError::Config)?;
        let (tx, rx) = mpsc::unbounded_channel::<Item>();
        let started = Instant::now();
        let plan_frame = frame.clone();

        let reader = async move {
            let mut aborts: Vec<tokio::task::AbortHandle> = vec![];
            let mut first_token: Option<Instant> = None;
            let mut usage = (None, None);
            let mut text = String::new();
            let mut n_cmds = 0usize;
            let mut stopped = false;
            let mut stream = self.provider.stream(request);
            let mut headers_t: Option<f64> = None;
            let mut line_start: Option<f64> = None;
            let mut done_queued = false;
            let mut handle = |parsed: Vec<Parsed>, now: f64, ls: Option<f64>, headers_t: Option<f64>| {
                for p in parsed {
                    if done_queued {
                        // `done` ends the turn: lines after it never run.
                        let raw = match &p {
                            Parsed::Command(c) => c.raw.clone(),
                            Parsed::Rejected(r) => r.raw.clone(),
                        };
                        self.say(&format!("ignored after done: {raw}"));
                        self.log("after_done", json!({"turn": turn, "raw": raw}));
                        continue;
                    }
                    let cmd = match p {
                        Parsed::Rejected(r) => {
                            self.say(&format!("rejected: {} ({})", py_repr(&r.raw), r.reason));
                            self.st()
                                .feedback
                                .push(format!("rejected {}: {}", py_repr(&r.raw), r.reason));
                            self.log("rejected", json!({"raw": r.raw, "reason": r.reason}));
                            continue;
                        }
                        Parsed::Command(c) => c,
                    };
                    n_cmds += 1;
                    let mut t = self.timing(turn, n_cmds as u32, &cmd.raw);
                    (t.frame_t, t.request_t, t.headers_t) = (Some(obs_t), Some(request_t), headers_t);
                    (t.line_start_t, t.line_done_t) = (Some(ls.unwrap_or(now)), Some(now));
                    self.say(&format!("cmd {turn}.{n_cmds}  {}", cmd.raw));
                    let plan = self.plan(&cmd, t.id);
                    let assessment = self.spawn_assess(&cmd, &plan_frame, plan, true);
                    if let Assessment::Pending(h) = &assessment {
                        aborts.push(h.abort_handle());
                    }
                    if cmd.verb == "done" {
                        done_queued = true;
                    }
                    let _ = tx.send((cmd, t, assessment));
                }
            };
            while let Some(ev) = stream.next().await {
                let now = self.clock.now();
                let ev = match ev {
                    Ok(ev) => ev,
                    Err(e) => {
                        return Err((e, aborts));
                    }
                };
                match ev {
                    StreamEvent::Headers => headers_t = Some(now),
                    StreamEvent::Usage { input, output } => usage = (input, output),
                    StreamEvent::Text(chunk) => {
                        first_token.get_or_insert_with(Instant::now);
                        text.push_str(&chunk);
                        if self.stopped() {
                            stopped = true;
                            break;
                        }
                        if line_start.is_none() && !crate::commands::text::py_strip(&chunk).is_empty() {
                            line_start = Some(now);
                        }
                        let parsed = parser.feed(&chunk);
                        if chunk.contains('\n') {
                            handle(parsed, now, line_start, headers_t);
                            line_start = if crate::commands::text::py_strip(parser.pending()).is_empty() {
                                None
                            } else {
                                Some(now)
                            };
                        }
                    }
                }
            }
            if !stopped {
                let rest = parser.flush();
                handle(rest, self.clock.now(), line_start, headers_t);
            }
            drop(tx);
            Ok(ReadOut {
                n_cmds,
                stopped,
                text,
                usage,
                first_token,
                prose: parser.prose,
            })
        };

        let dispatcher = self.dispatcher(rx, frame.clone());
        let replan_on = self.cfg.replan_check.unwrap_or(!self.cfg.dry_run) && !self.cfg.guide;
        let replan = async {
            if replan_on {
                self.replan_watch(request_t).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::pin!(reader, dispatcher, replan);
        let mut dispatched = false;
        // replan_watch returns once it has decided (a replan asks the reader
        // to stop); polling the finished future again panicked with "`async
        // fn` resumed after completion" and left the task active for good.
        let mut replanned = false;
        let read = loop {
            tokio::select! {
                r = &mut reader => break r,
                _ = &mut dispatcher, if !dispatched => dispatched = true,
                _ = &mut replan, if !replanned => replanned = true,
            }
        };
        let out = match read {
            Ok(out) => out,
            Err((e, aborts)) => {
                let msg = e.to_string();
                self.say(&format!("provider error: ProviderError: {}", take(&msg, 300)));
                self.log("provider_error", json!({"error": take(&msg, 500)}));
                for a in &aborts {
                    a.abort();
                }
                return Err(e);
            }
        };
        let ReadOut {
            n_cmds,
            stopped,
            text,
            usage,
            first_token,
            prose,
        } = out;
        if !dispatched {
            loop {
                tokio::select! {
                    _ = &mut dispatcher => break,
                    _ = &mut replan, if !replanned => replanned = true,
                }
            }
        }
        let ttft = first_token.map(|t| py_round((t - started).as_secs_f64() * 1000.0, 1));
        let last5: Vec<String> = prose[prose.len().saturating_sub(5)..].to_vec();
        self.log(
            "turn_done",
            json!({"turn": turn, "commands": n_cmds, "text": text, "prose": last5, "ttft_ms": ttft,
                   "input_tokens": usage.0, "output_tokens": usage.1}),
        );
        if n_cmds == 0 {
            self.st()
                .feedback
                .push("Your last reply had no valid command lines. Reply with commands only.".into());
            if let Some(p) = prose.last() {
                self.say(&format!("model prose (ignored): {}", py_repr(&take(p, 160))));
            }
        }
        Ok((n_cmds, stopped || self.killswitch.stopped()))
    }

    async fn dispatcher(&self, mut rx: mpsc::UnboundedReceiver<Item>, frame: Arc<ScreenFrame>) {
        while let Some((cmd, timing, assessment)) = rx.recv().await {
            // An overlapped step_done may still end the task.
            let mut hold = self.hold.subscribe();
            let _ = hold.wait_for(|go| *go).await;
            let id = timing.id;
            let verb = cmd.verb.clone();
            self.dispatch(cmd, timing, frame.clone(), assessment).await;
            if self.killswitch.stopped() {
                continue; // the lines left are skipped as interrupted
            }
            let ran = self.last_timing_is(id);
            let denied = ran.as_ref().is_some_and(|t| t.verdict() == "deny");
            if mutating(&verb) && !denied {
                self.st().turn_mutated = true;
            }
            if !self.cfg.dry_run
                && mutating(&verb)
                && let Some(t) = ran
            {
                self.spawn_app_watch(&t);
            }
        }
    }

    /// An unexpected screen change mid-stream (not right after our own
    /// action) asks `needs_replan`; a yes stops this turn.
    async fn replan_watch(&self, request_t: f64) {
        let mut checked = 0u64;
        let base = self.ring.newest();
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let Some(f) = self.ring.newest() else { continue };
            if !f.changed || f.t <= request_t || f.seq <= checked {
                continue;
            }
            if self.st().last_dispatch_t.is_some_and(|d| f.t - d < 1.0) {
                continue;
            }
            checked = f.seq;
            if self.small_change(&f, base.as_deref()) {
                continue; // a caret, a counter, the pointer: not a stale plan
            }
            let (task, plan) = {
                let st = self.st();
                let recent = &st.confirmed[st.confirmed.len().saturating_sub(6)..];
                let plan = if recent.is_empty() {
                    st.task.clone()
                } else {
                    recent.join("; ")
                };
                (st.task.clone(), plan)
            };
            let q = [decide::needs_replan()];
            let answers = self
                .decide(&q, &format!("Task: {task}\nPlan so far: {plan}"), &[(*f).clone()])
                .await;
            let p = answers
                .as_ref()
                .and_then(|a| a.first())
                .and_then(|a| a.probability)
                .unwrap_or(0.0);
            if p >= 0.6 {
                self.say(&format!("needs_replan p={p:.2}: stopping this turn"));
                self.st()
                    .feedback
                    .push("The screen changed unexpectedly; re-plan from the new screenshot.".into());
                self.interrupt("needs_replan");
                return;
            }
        }
    }

    /// The client says only a small region changed. Never small when a
    /// window appeared or closed, or the captured area changed size.
    pub(crate) fn small_change(&self, f: &ScreenFrame, base: Option<&ScreenFrame>) -> bool {
        if let Some(b) = base
            && (f.meta.get("windows") != b.meta.get("windows") || (f.width(), f.height()) != (b.width(), b.height()))
        {
            return false;
        }
        let Some(rect) = f.meta.get("changed_rect").and_then(|r| r.as_array()) else {
            return false;
        };
        if rect.is_empty() {
            return true;
        }
        if rect.len() != 4 {
            return false;
        }
        let n = |i: usize| rect[i].as_f64().unwrap_or(f64::INFINITY);
        n(2) * n(3) < self.cfg.replan_min_area * f64::from(f.width()) * f64::from(f.height())
    }
}
