//! One line at a time, in order: refusals, the safety gate, the executor.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{Assessment, Brain, TEXT_ROLES, global_shortcut, moves_focus, mutating};
use crate::act::events::OSEvent;
use crate::act::executor::ExecResult;
use crate::clock::{ActionTiming, py_round};
use crate::commands::keys::KeyHost;
use crate::commands::links::SCHEME;
use crate::commands::text::{py_strip, quote, take_chars};
use crate::commands::{Command, MAX_LABEL_CHARS, Parsed, draw, element_name, guide_verb, parse_line};
use crate::prompt::Platform;
use crate::safety::gate::{AX_FOCUS_FAILED, Action, FOCUS_KEYS, Keys, Verdict, leaves_field_at};
use crate::screen::ScreenFrame;

/// What the gate needs about where a line lands (`Brain._plan`).
pub(crate) struct Plan {
    pub targets: Vec<Map<String, Value>>,
    pub held: Keys,
}

pub(crate) type Unit<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

pub(crate) fn line(
    text: &str,
    frame: &ScreenFrame,
    host: KeyHost,
    elements: Option<&dyn crate::commands::Elements>,
) -> Option<Command> {
    let bounds = crate::commands::Bounds {
        width: Some(i64::from(frame.width())),
        height: Some(i64::from(frame.height())),
    };
    match parse_line(text, bounds, 0, elements, host) {
        Some(Parsed::Command(c)) => Some(c),
        _ => None,
    }
}

impl Brain {
    pub(crate) fn gate_context(&self) -> String {
        let st = self.st();
        let recent = &st.confirmed[st.confirmed.len().saturating_sub(4)..];
        format!("Task: {}\nRecent: {}", st.task, recent.join("; "))
    }

    /// Background mode refuses global shortcuts and the rest of their turn,
    /// never the move back and release that let go of the mouse.
    pub(crate) fn refuses(&self, cmd: &Command) -> bool {
        let st = self.st();
        if self.cfg.background && !st.releasing && (st.refused_turn || global_shortcut(cmd, self.cfg.platform())) {
            return true;
        }
        self.cfg.guide && !guide_verb(&cmd.verb)
    }

    /// A line that did not run was planned as if it would: drop the focus it planned.
    pub(crate) fn not_run(&self, cmd: &Command) {
        if moves_focus(cmd) {
            self.st().focus = None;
        }
    }

    fn refuse(&self, cmd: &Command, mut timing: ActionTiming, assessment: Assessment) {
        self.not_run(cmd);
        assessment.cancel();
        timing.dispatched_t = Some(self.clock.now());
        timing.extra.insert("verdict".into(), json!("deny"));
        if self.cfg.guide {
            {
                let mut st = self.st();
                st.confirmed
                    .push(format!("{} (refused: guide mode never acts)", cmd.as_written()));
                st.feedback.push(format!(
                    "{} refused: Guide mode never acts. Show it with point, circle or arrow and let the user do it.",
                    cmd.as_written()
                ));
            }
            self.say(&format!("  REFUSED {}: guide mode", cmd.raw));
            self.log("guide_refused", json!({"line": cmd.raw}));
            self.finish_timing(timing);
            return;
        }
        let first = {
            let mut st = self.st();
            if st.refused_turn {
                st.confirmed
                    .push(format!("{} (skipped: an earlier line was refused)", cmd.as_written()));
                false
            } else {
                st.refused_turn = true;
                st.confirmed
                    .push(format!("{} (refused: background mode)", cmd.as_written()));
                let can_open = self.cfg.app_client && self.cfg.platform() == Platform::Macos;
                let how = if can_open {
                    "To launch or switch to an app write open \"App Name\"."
                } else {
                    "Work inside the app you are given, or click inside one of its windows."
                };
                st.feedback.push(format!(
                    "{} refused: in Background mode keys reach only the app in front, so system shortcuts (app \
                     search, the app switcher) do nothing. {how} The rest of that turn was skipped.",
                    cmd.as_written()
                ));
                true
            }
        };
        if first {
            self.say(&format!("  REFUSED {}: background mode", cmd.raw));
            self.log("background_refused", json!({"line": cmd.raw}));
        }
        self.finish_timing(timing);
    }

    /// Check a draw line once (capability and limits). Some(timing back) when
    /// it may go on; None when refused here, with feedback for the model.
    pub(crate) fn refuses_draw(
        &self,
        cmd: &Command,
        mut timing: ActionTiming,
        assessment: &mut Option<Assessment>,
    ) -> Option<ActionTiming> {
        if !draw::ALL_DRAW_VERBS.contains(&cmd.verb.as_str()) {
            return Some(timing);
        }
        timing.extra.insert("draw_checked".into(), json!(true));
        let Some(why) = self.draw_refusal(cmd) else {
            return Some(timing);
        };
        if let Some(a) = assessment.take() {
            a.cancel();
        }
        timing.dispatched_t = Some(self.clock.now());
        timing.extra.insert("verdict".into(), json!("deny"));
        timing.extra.insert("soft".into(), json!(true));
        {
            let mut st = self.st();
            st.confirmed.push(format!("{} (not drawn: {why})", cmd.as_written()));
            st.feedback.push(format!("{} not drawn: {why}", cmd.as_written()));
        }
        self.say(&format!("  NOT DRAWN {}: {why}", cmd.raw));
        self.log("draw_refused", json!({"line": cmd.raw, "reason": why}));
        self.finish_timing(timing);
        None
    }

    fn draw_refusal(&self, cmd: &Command) -> Option<String> {
        if !self.cfg.draw && !draw::is_legacy(cmd) {
            return Some(
                "this client cannot draw that; use say, point, or plain circle, arrow and highlight lines without \
                 labels, ids or options"
                    .into(),
            );
        }
        let now = self.clock.now();
        self.st().draw_budget.check(cmd, now)
    }

    /// The client reported something about the drawings (`draw.event`).
    pub fn draw_event(&self, kind: &str, ids: &[String], by: &str) {
        let mut st = self.st();
        match kind {
            "cleared" => st.draw_budget.cleared(),
            "dismissed" => st.draw_budget.dismissed(ids),
            _ => {}
        }
        let line = draw::feedback_line(kind, ids, by);
        if !st.feedback.contains(&line) {
            st.feedback.push(line);
        }
    }

    /// The smallest element of this turn's table under a point.
    pub(crate) fn hit(&self, x: i64, y: i64) -> Option<Map<String, Value>> {
        let table = self.st().table.clone()?;
        table.hit(x, y).map(|(_, el)| el.clone())
    }

    /// `point X Y` on an element of this turn's table becomes `point #N`: the
    /// client then flies to the element's exact frame (re-read when it runs)
    /// instead of the model's pixel guess. The smallest element under the
    /// point wins; with none, the pixel point stays.
    fn snap(&self, cmd: Command) -> Command {
        if cmd.verb != "point_at" {
            return cmd;
        }
        let Some(table) = self.st().table.clone() else {
            return cmd;
        };
        let Some((n, el)) = table.hit(cmd.int("x"), cmd.int("y")) else {
            return cmd;
        };
        let given = cmd.args.get("label").and_then(Value::as_str).filter(|l| !l.is_empty());
        let label = given.map_or_else(|| take_chars(&element_name(el), MAX_LABEL_CHARS), str::to_string);
        let line = match given {
            Some(l) => format!("point #{n} {}", quote(l)),
            None => format!("point #{n}"),
        };
        let args = json!({"el": n, "element": el, "table": table.table, "label": label});
        let Value::Object(args) = args else { unreachable!() };
        let mut out = Command::new("el_point", args, &line, cmd.index);
        out.source = Some(cmd.as_written().to_string());
        out
    }

    /// The focused element as the client last reported it.
    pub fn client_focus(&self) -> Option<Map<String, Value>> {
        self.wire.as_ref().and_then(|w| w.client_focus())
    }

    /// What Space or Return would press: the planned focus and, unless a
    /// planned line may have moved it since, the client's report.
    fn focused(&self, focus: &Option<Map<String, Value>>, client_stale: bool) -> Vec<Map<String, Value>> {
        let mut out: Vec<Map<String, Value>> = focus.iter().cloned().collect();
        if !client_stale && let Some(f) = self.client_focus() {
            out.push(f);
        }
        out
    }

    /// The gate's view of a line; advances the planned pointer, focus and
    /// held keys. Call once per command, in command order.
    pub(crate) fn plan(&self, cmd: &Command, timing_id: u64) -> Plan {
        let (v, a) = (cmd.verb.as_str(), &cmd.args);
        let n = |k: &str| a.get(k).and_then(Value::as_i64).unwrap_or(0);
        let key = cmd.str("key");
        let keys = super::press_keys(cmd);
        let focus_key = (v == "press" && keys.iter().any(|k| FOCUS_KEYS.contains(&k.as_str())))
            || (v == "hold" && FOCUS_KEYS.contains(&key));
        let (pointer_at, focus, stale, planned_mouse) = {
            let st = self.st();
            (
                st.pointer_at,
                st.focus.clone(),
                st.client_stale,
                st.planned_held.contains("mouse"),
            )
        };
        let held: Keys = self.st().planned_held.clone();
        let mut out: Vec<Option<Map<String, Value>>> = vec![];
        if (v == "click" || v == "double") && a.contains_key("x") {
            out.push(self.hit(n("x"), n("y")));
        } else if v == "drag" {
            out.push(self.hit(n("x2"), n("y2")));
        } else if (v == "hold" || v == "release")
            && (key == "mouse" || (key == "all" && planned_mouse))
            && pointer_at.is_some()
        {
            let (x, y) = pointer_at.unwrap_or_default();
            out.push(self.hit(x, y));
        } else if focus_key || (v == "type" && cmd.str("text").chars().any(|c| matches!(c, ' ' | '\n' | '\r'))) {
            out.extend(self.focused(&focus, stale).into_iter().map(Some));
        }
        let targets: Vec<Map<String, Value>> = out.into_iter().flatten().collect();
        let mut st = self.st();
        if matches!(v, "move" | "click" | "double" | "scroll") && a.contains_key("x") {
            st.pointer_at = Some((n("x"), n("y")));
        } else if v == "drag" {
            st.pointer_at = Some((n("x2"), n("y2")));
        }
        if v == "hold" && key == "mouse" {
            let at = st.pointer_at;
            st.hold_points.insert(timing_id, at);
            st.planned_held.insert("mouse".into());
        } else if v == "hold" {
            st.planned_held.insert(key.to_string());
        } else if v == "release" && key == "all" {
            st.planned_held.clear();
        } else if v == "release" {
            st.planned_held.remove(key);
        }
        if moves_focus(cmd) {
            st.client_stale = true;
            if (v == "el_type" || v == "type") && leaves_field_at(cmd.str("text")).is_some() {
                // A typed Tab or Escape can move focus where the brain cannot name it.
                st.focus = None;
            } else if v == "el_focus" || v == "el_type" {
                st.focus = a.get("element").and_then(Value::as_object).cloned();
            } else if v == "type" {
                // typing stays in the focused element
            } else if matches!(v, "el_press" | "click" | "double") || focus_key {
                let el = if v == "el_press" {
                    a.get("element").and_then(Value::as_object).cloned()
                } else {
                    targets.first().cloned()
                };
                st.focus = el.filter(|e| {
                    e.get("role")
                        .and_then(Value::as_str)
                        .is_some_and(|r| TEXT_ROLES.contains(&r))
                });
            } else {
                st.focus = None;
            }
        }
        Plan { targets, held }
    }

    /// Start the gate's check of a line now; it runs while earlier lines dispatch.
    pub(crate) fn spawn_assess(
        &self,
        cmd: &Command,
        frame: &Arc<ScreenFrame>,
        plan: Plan,
        allow_fast: bool,
    ) -> Assessment {
        let gate = self.gate.clone();
        let (cmd, frame, context) = (cmd.clone(), frame.clone(), self.gate_context());
        Assessment::Pending(tokio::spawn(async move {
            gate.assess(
                &cmd,
                Some(&frame.image),
                &context,
                "",
                &plan.targets,
                &plan.held,
                allow_fast,
            )
            .await
        }))
    }

    async fn finalize(&self, cmd: &Command, v: Verdict) -> Verdict {
        self.wire_verdict(cmd, &v);
        let confirm = self.confirm.clone();
        self.gate
            .finalize(
                cmd,
                v,
                confirm.map(|c| move |cmd: &Command, v: &Verdict| c(cmd.clone(), v.clone())),
            )
            .await
    }

    /// The run is ending with the mouse button still down: move back to
    /// where it went down and let go there first, even after a stop.
    pub(crate) async fn let_go_before_exit(&self, why: &str) {
        if self.st().held_at.is_none() {
            return;
        }
        let Some(frame) = self.ring.newest() else { return };
        let Some(release) = line("release mouse", &frame, self.cfg.key_host(), None) else {
            return;
        };
        let now = self.clock.now();
        let mut timing = self.timing(0, 0, &format!("release mouse  [{why}]"));
        (
            timing.frame_t,
            timing.request_t,
            timing.line_start_t,
            timing.line_done_t,
        ) = (Some(frame.t), Some(now), Some(now), Some(now));
        timing.headers_t = Some(now);
        self.st().releasing = true;
        self.release_where_pressed(&release, &timing, frame).await;
        self.st().releasing = false;
    }

    /// `let_go_before_exit` within LET_GO_TIMEOUT, for a run ending on an
    /// error or a cancel.
    pub async fn let_go_bounded(&self, why: &str) {
        let _ = tokio::time::timeout(super::LET_GO_TIMEOUT, self.let_go_before_exit(why)).await;
        let stalled = {
            let mut st = self.st();
            st.releasing = false;
            std::mem::take(&mut st.moving_back)
        };
        // When the move back stalls (a slow client), the release still goes
        // out after it: the client runs lines in order. Commands that run in
        // this process cannot stall: nothing to send then.
        if stalled {
            self.release_after_stalled_move();
        }
    }

    /// A refused `release mouse` still leaves the button down: move back to
    /// where it went down and let go there, only once the move ran. Both
    /// lines skip the gate: they undo a press the gate allowed.
    pub(crate) fn release_where_pressed<'a>(
        &'a self,
        release: &'a Command,
        timing: &'a ActionTiming,
        frame: Arc<ScreenFrame>,
    ) -> Unit<'a> {
        Box::pin(async move {
            let Some(at) = self.st().held_at.take() else { return };
            let Some(back) = line(&format!("move {} {}", at.0, at.1), &frame, self.cfg.key_host(), None) else {
                return;
            };
            self.st().pointer_at = Some(at);
            for c in [back, release.clone()] {
                let ok = Verdict::new(Action::Allow, "release where pressed (the release was refused)");
                let now = self.clock.now();
                let mut t = self.timing(
                    timing.turn,
                    timing.index,
                    &format!("{}  [release where pressed]", c.raw),
                );
                (t.frame_t, t.request_t, t.headers_t, t.line_start_t, t.line_done_t) =
                    (timing.frame_t, Some(now), Some(now), Some(now), Some(now));
                let id = t.id;
                let is_move = c.verb == "move";
                self.st().moving_back = is_move;
                self.dispatch(c.clone(), t, frame.clone(), Assessment::Ready(ok)).await;
                self.st().moving_back = false;
                let ran = self
                    .last_timing_is(id)
                    .is_some_and(|t| t.verdict() == "allow" && !t.extra.contains_key("error"));
                if !ran {
                    self.say(&format!(
                        "  {} did not run: held input is let go where the button went down",
                        c.raw
                    ));
                    return;
                }
            }
        })
    }

    fn stop_on_refused(&self, cmd: &Command, why: &str) {
        if self.stops_on_refused_line && (mutating(&cmd.verb) || cmd.verb == "release") {
            self.killswitch.trigger(why);
        }
    }

    fn report(&self, events: &[OSEvent], verdict: &Verdict, timing: &ActionTiming) {
        let mut gate = verdict.action.as_str().to_string();
        if let Some(r) = verdict.risk {
            gate += &format!(
                " risk={r:.2} ({}, {:.0} ms)",
                verdict.backend,
                verdict.decision_ms.unwrap_or(0.0)
            );
        }
        if verdict.fast || verdict.action == Action::Confirm {
            gate += &format!(" [{}]", verdict.reason);
        }
        let evs: Vec<String> = events
            .iter()
            .filter(|e| e.kind.as_str() != "sleep")
            .map(OSEvent::describe)
            .collect();
        if self.cfg.show_events && !evs.is_empty() {
            let prefix = if self.cfg.dry_run { "would post" } else { "posted" };
            self.say(&format!("  {prefix}: {}", evs.join(" ")));
        }
        self.say(&format!("  gate: {gate} | {}", timing.format()));
    }

    fn task_cmd(&self, cmd: &Command) {
        let tasks = self.tasks();
        let op = cmd.str("op");
        let id = cmd.int("id");
        let msg = match op {
            "add" => match tasks.add(cmd.str("text"), false) {
                Ok(t) => {
                    let mut st = self.st();
                    if st.note_task_id.is_some() && t.status == "active" {
                        st.note_task_id = Some(t.id);
                    }
                    format!("task #{} added ({})", t.id, t.status)
                }
                Err(e) => format!("task not added: {e}"),
            },
            "activate" => {
                let ok = tasks.activate(id).ok().flatten();
                let mut st = self.st();
                if let Some(t) = &ok
                    && st.note_task_id.is_some()
                {
                    st.note_task_id = Some(t.id);
                }
                format!("task #{id} {}", if ok.is_some() { "activated" } else { "not found" })
            }
            "done" => {
                let ok = tasks.done(id).ok().flatten();
                format!("task #{id} {}", if ok.is_some() { "done" } else { "not found" })
            }
            _ => return,
        };
        drop(tasks);
        self.st().feedback.push(msg);
    }

    /// Crop the region from the frame for the next turn, enlarged up to 4x.
    fn inspect(&self, cmd: &Command, frame: &ScreenFrame) {
        let (x, y, w, h) = (cmd.int("x"), cmd.int("y"), cmd.int("w"), cmd.int("h"));
        let (fw, fh) = (i64::from(frame.width()), i64::from(frame.height()));
        let (left, top) = (x.max(0), y.max(0));
        let (right, bottom) = (fw.min(x + w), fh.min(y + h));
        if right <= left || bottom <= top {
            self.st()
                .feedback
                .push("inspect failed: region outside the screenshot".into());
            return;
        }
        let label = format!("inspect ({left}, {top}, {right}, {bottom})");
        let crop = image::load_from_memory(frame.image.jpeg.as_slice())
            .map_err(|e| e.to_string())
            .and_then(|img| {
                let crop = img.crop_imm(left as u32, top as u32, (right - left) as u32, (bottom - top) as u32);
                let (cw, ch) = (f64::from(crop.width()), f64::from(crop.height()));
                let scale = (640.0 / cw.max(ch).max(1.0)).min(4.0);
                let crop = if scale > 1.0 {
                    crop.resize_exact(
                        (cw * scale) as u32,
                        (ch * scale) as u32,
                        image::imageops::FilterType::CatmullRom,
                    )
                } else {
                    crop
                };
                rustfall_llm::Frame::from_image(crop, 0, 80)
            });
        match crop {
            Ok(img) => {
                let mut f = ScreenFrame::new(img, frame.t);
                f.label = label;
                self.st().extra_images.push(f);
            }
            Err(e) => self.st().feedback.push(format!("inspect failed: {e}")),
        }
    }

    pub(crate) fn spawn_app_watch(&self, timing: &ActionTiming) {
        let Some(t) = timing.dispatched_t else { return };
        let (ring, timings, id) = (self.ring.clone(), self.timings.clone(), timing.id);
        let timeout = Duration::from_secs_f64(self.cfg.app_response_timeout_s);
        let w = tokio::spawn(async move {
            if let Some(f) = ring.wait_change_after(t, timeout, None).await {
                let mut ts = timings.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(timing) = ts.iter_mut().find(|x| x.id == id) {
                    timing.app_response_t = Some(f.t);
                    timing.extra.insert("app_frame_seq".into(), json!(f.seq));
                }
            }
        });
        super::lock(&self.watchers).push(w);
    }

    fn repeats(&self, cmd: &Command) -> bool {
        let mut st = self.st();
        let i = st.turn_actions.len();
        st.turn_actions.push(cmd.as_written().to_string());
        st.repeat_streak >= 1 && st.prev_actions.len() > i && st.turn_actions[..] == st.prev_actions[..=i]
    }

    pub(crate) fn dispatch(
        &self,
        cmd: Command,
        timing: ActionTiming,
        frame: Arc<ScreenFrame>,
        assessment: Assessment,
    ) -> Unit<'_> {
        if let Some(w) = &self.wire
            && cmd.verb != "point"
            && !self.refuses(&cmd)
        {
            // Not for `point`: the pointer lane returns lines, and each one
            // comes back through here. Refused lines get no command id.
            return self.wire_dispatch(w.clone(), cmd, timing, frame, assessment);
        }
        Box::pin(self.dispatch_inner(cmd, timing, frame, assessment))
    }

    pub(crate) async fn dispatch_inner(
        &self,
        cmd: Command,
        mut timing: ActionTiming,
        frame: Arc<ScreenFrame>,
        assessment: Assessment,
    ) {
        let releasing = self.st().releasing;
        if self.stopped() && !releasing {
            self.not_run(&cmd);
            self.st()
                .confirmed
                .push(format!("{} (skipped: interrupted)", cmd.as_written()));
            assessment.cancel();
            return;
        }
        self.st().turn_verbs.insert(cmd.verb.clone());
        if self.refuses(&cmd) {
            self.refuse(&cmd, timing, assessment);
            return;
        }
        let mut assessment = Some(assessment);
        if !timing.extra.contains_key("draw_checked") {
            match self.refuses_draw(&cmd, timing, &mut assessment) {
                Some(t) => timing = t,
                None => return,
            }
        }
        let mut assessment = assessment.unwrap_or(Assessment::None);
        if mutating(&cmd.verb) && self.repeats(&cmd) {
            self.not_run(&cmd);
            assessment.cancel();
            self.finalize(&cmd, Verdict::new(Action::Deny, "repeated action")).await;
            timing.dispatched_t = Some(self.clock.now());
            timing.extra.insert("verdict".into(), json!("deny"));
            timing.extra.insert("repeat_skipped".into(), json!(true));
            {
                let mut st = self.st();
                let shown = if cmd.verb == "type" || cmd.verb == "el_type" {
                    "type [redacted]".to_string()
                } else {
                    cmd.as_written().to_string()
                };
                st.repeat_blocked.push(shown);
                st.confirmed.push(format!(
                    "{} (skipped: the same action already ran in the last two turns)",
                    cmd.as_written()
                ));
            }
            self.say(&format!("  SKIPPED {}: repeated", cmd.raw));
            self.log("repeat_skipped", json!({"line": cmd.raw}));
            self.finish_timing(timing);
            return;
        }
        {
            let mut st = self.st();
            st.showed = true;
            if cmd.verb == "inspect" {
                st.inspected = true;
            }
        }
        let cmd = self.snap(cmd);
        if cmd.verb == "point" {
            // The pointer lane arrives with `serve` (M2).
            assessment.cancel();
            timing.extra.insert("verdict".into(), json!("allow"));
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
        }
        // A note belongs to the task at dispatch time.
        let mut note_task: Option<i64> = None;
        if cmd.verb == "note" {
            note_task = match self.st().note_task_id {
                Some(id) => Some(id),
                None => self.tasks().active().ok().flatten().map(|t| t.id),
            };
        }
        match cmd.verb.as_str() {
            "task" => self.task_cmd(&cmd),
            "say" => {
                self.say(&format!("say: \"{}\"", cmd.str("text")));
                self.st().said.push(cmd.str("text").to_string());
            }
            "answer" | "el_answer" => {
                self.say(&format!("answer: {} chars", cmd.str("text").chars().count()));
                self.st().said.push(cmd.str("text").to_string());
            }
            "inspect" => self.inspect(&cmd, &frame),
            "done" => {
                let text = cmd.str("text");
                self.st().done_summary = Some(if text.is_empty() {
                    "done".into()
                } else {
                    text.to_string()
                });
            }
            _ => {}
        }
        let mouse = (cmd.verb == "hold" || cmd.verb == "release") && cmd.str("key") == "mouse";
        let assessed = match assessment {
            Assessment::None => {
                let plan = self.plan(&cmd, timing.id);
                if mouse && cmd.verb == "hold" && self.st().hold_points.get(&timing.id).copied().flatten().is_none() {
                    None
                } else {
                    let context = self.gate_context();
                    Some(
                        self.gate
                            .assess(&cmd, Some(&frame.image), &context, "", &plan.targets, &plan.held, true)
                            .await,
                    )
                }
            }
            other => {
                assessment = other;
                None
            }
        };
        let hold_at = if mouse && cmd.verb == "hold" {
            self.st().hold_points.remove(&timing.id).flatten()
        } else {
            None
        };
        let mut verdict = if mouse && cmd.verb == "hold" && hold_at.is_none() {
            // With no known point a refused release could not move back: refuse the hold.
            assessment.cancel();
            self.st().feedback.push(format!(
                "{} refused: move the pointer to the start point first (move X Y), then hold mouse.",
                cmd.as_written()
            ));
            Verdict::new(
                Action::Deny,
                "hold mouse needs a move or click first, so a refused release can let go safely",
            )
        } else {
            let v = match (assessed, assessment) {
                (Some(v), _) => v,
                (None, Assessment::Ready(v)) => v,
                (None, Assessment::Pending(h)) => h
                    .await
                    .unwrap_or_else(|_| Verdict::new(Action::Deny, "the safety check did not finish")),
                (None, Assessment::None) => Verdict::new(Action::Deny, "the safety check did not run"),
            };
            self.finalize(&cmd, v).await
        };
        record_verdict(&mut timing, &verdict);
        if verdict.action == Action::Deny {
            if draw::ALL_DRAW_VERBS.contains(&cmd.verb.as_str()) {
                self.st().draw_budget.release(&cmd);
            }
            timing.dispatched_t = Some(self.clock.now());
            self.st()
                .confirmed
                .push(format!("{} (denied: {})", cmd.as_written(), verdict.reason));
            self.say(&format!("  DENIED {}: {}", cmd.raw, verdict.reason));
            let t = timing.clone();
            self.finish_timing(timing);
            let held_at = self.st().held_at.is_some();
            let key = cmd.str("key");
            let lets_go = cmd.verb == "release" && (key == "mouse" || (key == "all" && held_at));
            if lets_go {
                self.release_where_pressed(&cmd, &t, frame.clone()).await;
            } else if mouse && cmd.verb == "hold" {
                self.st().planned_held.remove("mouse"); // the button never went down
            }
            self.not_run(&cmd);
            self.stop_on_refused(&cmd, &format!("{} denied", cmd.verb));
            return;
        }
        let changes0 = self.ring.changes();
        let seq0 = self.ring.seq();
        let mut res = if verdict.fast {
            let mut fast = cmd.clone();
            fast.args.insert("ax_only".into(), json!(true));
            self.executor.execute(&fast, Some(&frame)).await
        } else {
            self.executor.execute(&cmd, Some(&frame)).await
        };
        if verdict.fast && res.error.as_deref().is_some_and(|e| e.starts_with(AX_FOCUS_FAILED)) {
            // The fast path assumed accessibility focus and the field refused it:
            // check the line the normal way, then send it without the flag.
            self.say(&format!("  {}: AX focus failed, checking it the normal way", cmd.raw));
            self.log("fast_path_fallback", json!({"line": cmd.raw}));
            let context = self.gate_context();
            let held = self.st().planned_held.clone();
            let v = self
                .gate
                .assess(&cmd, Some(&frame.image), &context, "", &[], &held, false)
                .await;
            verdict = self.finalize(&cmd, v).await;
            timing.extra.insert("verdict".into(), json!(verdict.action.as_str()));
            timing.extra.insert("risk_backend".into(), json!(verdict.backend));
            if let Some(r) = verdict.risk {
                timing.extra.insert("risk".into(), json!(py_round(r, 3)));
            }
            res = if verdict.action == Action::Deny {
                ExecResult::failed(cmd.clone(), format!("denied: {}", verdict.reason))
            } else {
                self.executor.execute(&cmd, Some(&frame)).await
            };
        }
        timing.dispatched_t = Some(res.posted_t.unwrap_or_else(|| self.clock.now()));
        let key = cmd.str("key");
        {
            let mut st = self.st();
            if moves_focus(&cmd) {
                st.focus_moved_at = Some(std::time::Instant::now());
                if let Some(w) = &self.wire {
                    w.focus_moved();
                }
            }
            if mouse && res.error.is_none() {
                st.held_at = if cmd.verb == "hold" { hold_at } else { None };
            } else if cmd.verb == "release" && key == "all" && res.error.is_none() {
                st.held_at = None;
            }
            if mutating(&cmd.verb) {
                st.last_dispatch_t = timing.dispatched_t;
                st.last_posted_client_t = res.posted_client_t;
                if res.error.is_none() {
                    st.last_mutating_cmd = Some(cmd.clone());
                    st.changes_at_mutation = changes0;
                    st.seq_at_mutation = seq0;
                }
            }
            let mut status = match &res.error {
                None => "ok".to_string(),
                Some(e) => format!("error: {e}"),
            };
            if self.cfg.dry_run && !res.events.is_empty() {
                status = "ok, simulated".into();
            }
            if verdict.action == Action::Confirm && self.cfg.dry_run {
                status += ", would ask user";
            }
            st.confirmed.push(format!("{} ({status})", cmd.as_written()));
        }
        self.report(&res.events, &verdict, &timing);
        if cmd.verb == "note" && res.error.is_none() {
            let _ = self.tasks().note_for(note_task, cmd.str("text"));
        }
        if cmd.verb == "open" && res.error.is_none() {
            // A URL names a resource, not the app that handles it.
            let text = cmd.str("text");
            self.st().opened = if SCHEME.is_match(py_strip(text)) {
                None
            } else {
                Some(text.to_string())
            };
        }
        if let Some(err) = &res.error {
            timing.extra.insert("error".into(), json!(err));
            self.not_run(&cmd);
            let mut st = self.st();
            if draw::ALL_DRAW_VERBS.contains(&cmd.verb.as_str()) {
                st.draw_budget.release(&cmd); // not on screen: its kept slot is free
            }
            st.feedback.push(format!("{} failed: {err}", cmd.as_written()));
            drop(st);
            self.stop_on_refused(&cmd, &format!("{} failed: {err}", cmd.verb));
        }
        self.finish_timing(timing);
    }

    /// Labels of the crops `inspect` made for the next turn.
    pub fn inspect_labels(&self) -> Vec<String> {
        self.st().extra_images.iter().map(|f| f.label.clone()).collect()
    }
}

fn record_verdict(timing: &mut ActionTiming, v: &Verdict) {
    timing.extra.insert("verdict".into(), json!(v.action.as_str()));
    if v.fast {
        timing.extra.insert("risk_backend".into(), json!(v.backend));
    }
    if let Some(r) = v.risk {
        timing.extra.insert("risk".into(), json!(py_round(r, 3)));
        timing
            .extra
            .insert("risk_ms".into(), json!(py_round(v.decision_ms.unwrap_or(0.0), 1)));
        timing.extra.insert("risk_backend".into(), json!(v.backend));
    }
}
