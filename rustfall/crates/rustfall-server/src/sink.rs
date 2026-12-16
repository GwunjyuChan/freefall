//! Where a session's allowed lines go: to the client, one acknowledged
//! `computer.commands` at a time (`server/dispatch.py` WireSink).

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use base64::Engine;
use rustfall_brain::act::events::{HeldState, OSEvent};
use rustfall_brain::act::executor::{CommandSink, ExecFuture, ExecResult};
use rustfall_brain::brain::target;
use rustfall_brain::commands::{Command, element_ref_verb, guide_verb};
use rustfall_brain::safety::killswitch::KillSwitch;
use rustfall_brain::screen::{FrameSource, ScreenFrame};
use serde_json::{Map, Value, json};

use crate::hints::CLIPBOARD_NOTICE;
use crate::session::Session;

/// How long the client has to acknowledge a line.
pub const ACK_TIMEOUT_S: f64 = 30.0;

pub struct WireSink {
    s: Weak<Session>,
    /// A scripted planner (fake:) drives this sink: its lines never leave dry-run.
    scripted: bool,
    killswitch: Arc<KillSwitch>,
    clipboard_said: AtomicBool,
}

impl WireSink {
    pub fn new(s: Weak<Session>, scripted: bool) -> Self {
        Self {
            s,
            scripted,
            killswitch: Arc::new(KillSwitch::default()),
            clipboard_said: AtomicBool::new(false),
        }
    }

    async fn run(&self, cmd: &Command, frame: Option<&ScreenFrame>) -> ExecResult {
        let Some(s) = self.s.upgrade() else {
            return ExecResult::failed(cmd.clone(), "session closed");
        };
        let newest = s.ring.newest();
        let Some(frame) = frame.or(newest.as_deref()) else {
            return ExecResult::failed(cmd.clone(), "no frame");
        };
        let mode = s.mode();
        if self.scripted && !s.scripted_ok(&mode) {
            return ExecResult::failed(cmd.clone(), "dry_run_only");
        }
        if mode == "guide" && !guide_verb(&cmd.verb) {
            // The brain refuses these first; this holds even if a caller skips it.
            return ExecResult::failed(cmd.clone(), "guide_mode: Guide never acts");
        }
        if cmd.verb == "say" {
            s.emit("say", json!({"text": cmd.str("text")}));
        }
        if cmd.verb == "task" {
            s.publish_tasks();
        }
        if let Err(e) = s.validate_mode(&mode) {
            return ExecResult::failed(cmd.clone(), e);
        }
        if stale(cmd, frame, newest.as_deref(), s.clock.now()) {
            return ExecResult::failed(cmd.clone(), "stale_target");
        }
        if cmd.verb == "inspect" {
            s.emit(
                "ink.draw",
                json!({"shape": "rect", "params": cmd.args, "color": "#4285ff", "ttl_ms": 1200}),
            );
        }
        let cmd_id = s.cmd_id();
        let mut item = Map::new();
        item.insert("cmd_id".into(), json!(cmd_id));
        item.insert("line".into(), json!(cmd.raw));
        item.insert("seq".into(), json!(frame.seq));
        item.insert("frame_seq".into(), json!(frame.seq));
        item.insert("mode".into(), json!(mode));
        if let Some(point) = target(cmd, frame) {
            item.insert("target".into(), point);
        }
        if cmd.verb == "copy" {
            // Cut from the frame the model looked at: exactly what it asked
            // for and nothing the client did not send.
            match crop_png(frame, cmd.int("x"), cmd.int("y"), cmd.int("w"), cmd.int("h")) {
                Some(image) => {
                    item.insert("image".into(), image);
                }
                None => {
                    return ExecResult::failed(cmd.clone(), "bad_command: nothing to copy in that region");
                }
            }
        }
        if element_ref_verb(&cmd.verb) {
            let Some(table) = cmd.args.get("table").filter(|t| !t.is_null()) else {
                return ExecResult::failed(cmd.clone(), "no element table");
            };
            // The client resolves #N in this table and re-reads the element.
            item.insert(
                "element".into(),
                json!({"table": table, "n": cmd.args.get("el").cloned().unwrap_or(Value::Null)}),
            );
            if cmd.args.get("ax_only").and_then(Value::as_bool) == Some(true) {
                // The line took the gate's fast path: no click or keys at the
                // element's centre if accessibility focus fails.
                item.insert("ax_only".into(), json!(true));
            }
        }
        s.label("Working");
        s.set_sent_cmd_id(&cmd_id);
        let reply = s
            .request(&cmd_id, "computer.commands", ACK_TIMEOUT_S, json!({"cmds": [item]}))
            .await;
        let ok = reply.as_ref().and_then(|r| r.get("ok")).and_then(Value::as_bool) == Some(true);
        if !ok {
            let err = reply
                .as_ref()
                .and_then(|r| r.get("error"))
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .unwrap_or("no acknowledgement");
            return ExecResult::failed(cmd.clone(), err);
        }
        if cmd.verb == "copy" && mode != "dry-run" && !self.clipboard_said.swap(true, Ordering::SeqCst) {
            // The picture replaced whatever the user had copied: say so, once per task.
            s.emit("say", json!({"text": s.lang().tr(CLIPBOARD_NOTICE)}));
        }
        if cmd.verb == "scroll" {
            // "again" / "a little more" repeat it (instant commands).
            s.note_scroll(cmd.int("dx"), cmd.int("dy"));
        }
        let at = reply.as_ref().and_then(|r| r.get("at"));
        let client_t = match at {
            Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
            _ => None,
        };
        ExecResult {
            posted_t: Some(s.clock.now()),
            posted_client_t: client_t,
            ..ExecResult::new(cmd.clone())
        }
    }
}

impl CommandSink for WireSink {
    fn held(&self) -> HeldState {
        HeldState {
            keys: self.s.upgrade().map(|s| s.reported_held_list()).unwrap_or_default(),
            button: None,
        }
    }

    fn killswitch(&self) -> Arc<KillSwitch> {
        self.killswitch.clone()
    }

    fn execute<'a>(&'a self, cmd: &'a Command, frame: Option<&'a ScreenFrame>) -> ExecFuture<'a> {
        Box::pin(self.run(cmd, frame))
    }

    /// The client lets go on its own when a task stops: nothing to post here.
    fn release_all(&self) -> Vec<OSEvent> {
        vec![]
    }
}

/// `copy X Y W H`: that region of the frame as a base64 PNG with its size,
/// clipped to the frame, or None when nothing of it is inside.
pub fn crop_png(frame: &ScreenFrame, x: i64, y: i64, w: i64, h: i64) -> Option<Value> {
    let img = image::load_from_memory_with_format(frame.image.jpeg.as_slice(), image::ImageFormat::Jpeg).ok()?;
    let (iw, ih) = (i64::from(img.width()), i64::from(img.height()));
    let (left, top) = (x.max(0), y.max(0));
    let (right, bottom) = (iw.min(x + w), ih.min(y + h));
    if right - left < 2 || bottom - top < 2 {
        return None;
    }
    let crop = img
        .crop_imm(left as u32, top as u32, (right - left) as u32, (bottom - top) as u32)
        .to_rgb8();
    let mut buf = Cursor::new(Vec::new());
    crop.write_to(&mut buf, image::ImageFormat::Png).ok()?;
    Some(json!({
        "png": base64::engine::general_purpose::STANDARD.encode(buf.into_inner()),
        "width": crop.width(),
        "height": crop.height(),
    }))
}

/// The line was planned on a frame that no longer shows what is at its
/// target now: older than 1.5 s, and the newest frame differs in size,
/// display or the pixels around the target.
pub fn stale(cmd: &Command, frame: &ScreenFrame, latest: Option<&ScreenFrame>, now: f64) -> bool {
    if element_ref_verb(&cmd.verb) {
        return false; // the client re-reads the element itself before acting
    }
    let (Some(point), Some(latest)) = (target(cmd, frame), latest) else {
        return false;
    };
    if latest.seq == frame.seq || now - frame.t <= 1.5 {
        return false;
    }
    if (frame.width(), frame.height(), frame.meta.get("display"))
        != (latest.width(), latest.height(), latest.meta.get("display"))
    {
        return true;
    }
    if frame.image.jpeg == latest.image.jpeg {
        return false;
    }
    let num = |v: Option<&Value>| v.and_then(Value::as_i64);
    let (Some(x), Some(y)) = (num(point.get("x")), num(point.get("y"))) else {
        return false;
    };
    let u = num(cmd.args.get("x2")).unwrap_or(x);
    let v = num(cmd.args.get("y2")).unwrap_or(y);
    let (x0, y0, x1, y1) = (x.min(u) - 8, y.min(v) - 8, x.max(u) + 9, y.max(v) + 9);
    let pixels = |f: &ScreenFrame| -> Option<Vec<u8>> {
        let img = image::load_from_memory_with_format(f.image.jpeg.as_slice(), image::ImageFormat::Jpeg)
            .ok()?
            .to_rgb8();
        let mut out = Vec::new();
        for py in y0..y1 {
            for px in x0..x1 {
                // Outside the image counts as black, as PIL pads a crop.
                let inside = px >= 0 && py >= 0 && (px as u32) < img.width() && (py as u32) < img.height();
                out.extend_from_slice(&if inside {
                    img.get_pixel(px as u32, py as u32).0
                } else {
                    [0, 0, 0]
                });
            }
        }
        Some(out)
    };
    pixels(frame) != pixels(latest)
}
