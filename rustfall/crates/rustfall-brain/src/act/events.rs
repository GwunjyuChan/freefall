//! Command -> OS input events (`act/events.py`). Pure, so dry-run and tests
//! see exactly what live mode would post.

use crate::commands::Command;
use crate::commands::keys::{KEY_CODES, MODIFIER_FLAGS, is_modifier};
use crate::commands::text::{py_repr, take_chars};

use super::mapping::Mapping;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    MouseMove,
    MouseDown,
    MouseUp,
    MouseDrag,
    KeyDown,
    KeyUp,
    Scroll,
    Unicode,
    Sleep,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MouseMove => "mouse_move",
            Self::MouseDown => "mouse_down",
            Self::MouseUp => "mouse_up",
            Self::MouseDrag => "mouse_drag",
            Self::KeyDown => "key_down",
            Self::KeyUp => "key_up",
            Self::Scroll => "scroll",
            Self::Unicode => "unicode",
            Self::Sleep => "sleep",
        }
    }

    fn mouse(self) -> bool {
        matches!(
            self,
            Self::MouseMove | Self::MouseDown | Self::MouseUp | Self::MouseDrag
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OSEvent {
    pub kind: EventKind,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub button: String,
    pub click_state: i64,
    pub keycode: Option<u16>,
    pub key: Option<String>,
    pub flags: u64,
    pub text: Option<String>,
    pub dx: i64,
    pub dy: i64,
    pub ms: i64,
}

impl OSEvent {
    pub fn new(kind: EventKind) -> Self {
        Self {
            kind,
            x: None,
            y: None,
            button: "left".into(),
            click_state: 1,
            keycode: None,
            key: None,
            flags: 0,
            text: None,
            dx: 0,
            dy: 0,
            ms: 0,
        }
    }

    pub fn at(kind: EventKind, x: f64, y: f64, flags: u64) -> Self {
        Self {
            x: Some(x),
            y: Some(y),
            flags,
            ..Self::new(kind)
        }
    }

    pub fn key(kind: EventKind, key: &str, flags: u64) -> Self {
        Self {
            keycode: key_code(key),
            key: Some(key.into()),
            flags,
            ..Self::new(kind)
        }
    }

    pub fn sleep(ms: i64) -> Self {
        Self {
            ms,
            ..Self::new(EventKind::Sleep)
        }
    }

    pub fn with_button(mut self, button: &str) -> Self {
        self.button = button.into();
        self
    }

    pub fn describe(&self) -> String {
        let k = self.kind;
        if k.mouse() {
            let extra = if k != EventKind::MouseMove {
                format!(" {}", self.button)
            } else {
                String::new()
            };
            let cs = if matches!(k, EventKind::MouseDown | EventKind::MouseUp) && self.click_state > 1 {
                format!(" n={}", self.click_state)
            } else {
                String::new()
            };
            let where_ = match (self.x, self.y) {
                (Some(x), Some(y)) => format!("{x:.1},{y:.1}"),
                _ => "cursor".into(),
            };
            return format!("{}({where_}){extra}{cs}{}", k.as_str(), flags_suffix(self.flags));
        }
        match k {
            EventKind::KeyDown | EventKind::KeyUp => format!(
                "{}({}=0x{:02x}){}",
                k.as_str(),
                self.key.as_deref().unwrap_or("None"),
                self.keycode.unwrap_or(0),
                flags_suffix(self.flags)
            ),
            EventKind::Scroll => format!(
                "scroll({:.1},{:.1} dx={} dy={})",
                self.x.unwrap_or(0.0),
                self.y.unwrap_or(0.0),
                self.dx,
                self.dy
            ),
            EventKind::Unicode => {
                let t = self.text.as_deref().unwrap_or("");
                let more = if t.chars().count() > 40 { "..." } else { "" };
                format!("unicode({}{more})", py_repr(&take_chars(t, 40)))
            }
            EventKind::Sleep => format!("sleep({}ms)", self.ms),
            _ => k.as_str().into(),
        }
    }
}

fn flags_suffix(flags: u64) -> String {
    if flags == 0 {
        String::new()
    } else {
        format!(" flags=0x{flags:x}")
    }
}

pub fn key_code(key: &str) -> Option<u16> {
    KEY_CODES.iter().find(|(k, _)| *k == key).map(|(_, c)| *c)
}

pub fn flags_for<'a>(keys: impl IntoIterator<Item = &'a str>) -> u64 {
    keys.into_iter()
        .map(|k| {
            MODIFIER_FLAGS
                .iter()
                .find(|(m, _)| *m == k)
                .map(|(_, f)| *f)
                .unwrap_or(0)
        })
        .fold(0, |a, b| a | b)
}

/// Keys and the mouse button held down, in press order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeldState {
    pub keys: Vec<String>,
    pub button: Option<String>,
}

impl HeldState {
    pub fn modifiers(&self) -> Vec<&str> {
        self.keys
            .iter()
            .map(String::as_str)
            .filter(|k| is_modifier(k))
            .collect()
    }

    pub fn flags(&self) -> u64 {
        flags_for(self.modifiers())
    }

    pub fn describe(&self) -> String {
        let mut parts = self.keys.clone();
        if let Some(b) = &self.button {
            parts.push(format!("mouse:{b}"));
        }
        if parts.is_empty() {
            "none".into()
        } else {
            parts.join(", ")
        }
    }
}

/// Pixels per scroll "line" in the screenshot space the model sees.
pub const SCROLL_PX_PER_LINE: f64 = 40.0;
/// CGEventKeyboardSetUnicodeString handles up to 20 UTF-16 units; Python
/// slices by code point, and so does this.
pub const TYPE_CHUNK: usize = 20;

/// A key event; an unknown key name is an error, as Python's KeyError.
fn key_ev(kind: EventKind, key: &str, flags: u64) -> Result<OSEvent, String> {
    if key_code(key).is_none() {
        return Err(format!("unknown key {}", py_repr(key)));
    }
    Ok(OSEvent::key(kind, key, flags))
}

fn num(cmd: &Command, k: &str) -> f64 {
    cmd.args.get(k).and_then(serde_json::Value::as_f64).unwrap_or(0.0)
}

fn scroll_lines(px: f64) -> i64 {
    if px == 0.0 {
        return 0;
    }
    let lines = -(px / SCROLL_PX_PER_LINE).round_ties_even() as i64;
    if lines == 0 {
        if px > 0.0 { -1 } else { 1 }
    } else {
        lines
    }
}

/// Translate one command. Changes `held` for hold and release.
pub fn plan_events(cmd: &Command, mapping: Option<&Mapping>, held: &mut HeldState) -> Result<Vec<OSEvent>, String> {
    use EventKind::*;
    let f = held.flags();
    let v = cmd.verb.as_str();
    let m = match (v, mapping) {
        ("move" | "click" | "double" | "scroll" | "drag", None) => {
            return Err("pointer command without a frame mapping".into());
        }
        (_, m) => m,
    };
    let global = |xk: &str, yk: &str| m.map(|m| m.to_global(num(cmd, xk), num(cmd, yk))).unwrap_or((0.0, 0.0));
    Ok(match v {
        "move" => {
            let (x, y) = global("x", "y");
            match &held.button {
                // Moving with a held button is a drag.
                Some(b) => vec![OSEvent::at(MouseDrag, x, y, f).with_button(b)],
                None => vec![OSEvent::at(MouseMove, x, y, f)],
            }
        }
        "click" | "double" => {
            let (x, y) = global("x", "y");
            let button = cmd.args.get("button").and_then(|b| b.as_str()).unwrap_or("left");
            let count = if v == "double" {
                2
            } else {
                cmd.args.get("count").and_then(|c| c.as_i64()).unwrap_or(1)
            };
            let mut evs = vec![OSEvent::at(MouseMove, x, y, f)];
            for n in 1..=count {
                for kind in [MouseDown, MouseUp] {
                    evs.push(OSEvent {
                        click_state: n,
                        ..OSEvent::at(kind, x, y, f).with_button(button)
                    });
                }
            }
            evs
        }
        "drag" => {
            let (x1, y1) = global("x1", "y1");
            let (x2, y2) = global("x2", "y2");
            let mut evs = vec![
                OSEvent::at(MouseMove, x1, y1, f),
                OSEvent::at(MouseDown, x1, y1, f),
                OSEvent::sleep(50),
            ];
            let steps = 8.0;
            for i in 1..=8 {
                let i = f64::from(i);
                evs.push(OSEvent::at(
                    MouseDrag,
                    x1 + (x2 - x1) * i / steps,
                    y1 + (y2 - y1) * i / steps,
                    f,
                ));
                evs.push(OSEvent::sleep(12));
            }
            evs.push(OSEvent::at(MouseUp, x2, y2, f));
            evs
        }
        "scroll" => {
            let (x, y) = global("x", "y");
            // Positive dy moves the content down the page; CGEvent lines: negative = down.
            let ev = OSEvent {
                dx: scroll_lines(num(cmd, "dx")),
                dy: scroll_lines(num(cmd, "dy")),
                ..OSEvent::at(Scroll, x, y, f)
            };
            vec![OSEvent::at(MouseMove, x, y, f), ev]
        }
        "type" => {
            let chars: Vec<char> = cmd.str("text").chars().collect();
            chars
                .chunks(TYPE_CHUNK)
                .map(|c| OSEvent {
                    text: Some(c.iter().collect()),
                    flags: f,
                    ..OSEvent::new(Unicode)
                })
                .collect()
        }
        "press" => {
            let keys: Vec<&str> = cmd
                .args
                .get("keys")
                .and_then(|k| k.as_array())
                .map(|a| a.iter().filter_map(|k| k.as_str()).collect())
                .unwrap_or_default();
            let mods: Vec<&str> = keys.iter().copied().filter(|k| is_modifier(k)).collect();
            let mains: Vec<&str> = keys.iter().copied().filter(|k| !is_modifier(k)).collect();
            let flags = f | flags_for(mods.iter().copied());
            let mut evs = vec![];
            let mut acc = f;
            for m in &mods {
                acc |= flags_for([*m]);
                evs.push(key_ev(KeyDown, m, acc)?);
            }
            for k in &mains {
                evs.push(key_ev(KeyDown, k, flags)?);
                evs.push(key_ev(KeyUp, k, flags)?);
            }
            for m in mods.iter().rev() {
                acc &= !flags_for([*m]) | f;
                evs.push(key_ev(KeyUp, m, acc)?);
            }
            evs
        }
        "hold" if cmd.str("key") == "mouse" => {
            if held.button.is_some() {
                return Ok(vec![]);
            }
            let b = cmd
                .args
                .get("button")
                .and_then(|b| b.as_str())
                .unwrap_or("left")
                .to_string();
            held.button = Some(b.clone());
            vec![OSEvent {
                flags: f,
                ..OSEvent::new(MouseDown).with_button(&b)
            }]
        }
        "release" if cmd.str("key") == "mouse" => match held.button.take() {
            None => vec![],
            Some(b) => vec![OSEvent {
                flags: f,
                ..OSEvent::new(MouseUp).with_button(&b)
            }],
        },
        "hold" => {
            let k = cmd.str("key").to_string();
            if held.keys.contains(&k) {
                return Ok(vec![]);
            }
            held.keys.push(k.clone());
            vec![key_ev(KeyDown, &k, held.flags())?]
        }
        "release" => {
            let k = cmd.str("key");
            if k == "all" {
                return Ok(release_all(held));
            }
            let Some(i) = held.keys.iter().position(|h| h == k) else {
                return Ok(vec![]);
            };
            held.keys.remove(i);
            vec![key_ev(KeyUp, k, held.flags())?]
        }
        "wait" => vec![OSEvent::sleep(cmd.int("ms"))],
        _ => vec![], // say, done, note, task, inspect: no OS input
    })
}

/// Let go of everything `held` keeps down: the button first, then keys in
/// reverse press order.
pub fn release_all(held: &mut HeldState) -> Vec<OSEvent> {
    let mut evs = vec![];
    if let Some(b) = held.button.take() {
        evs.push(OSEvent::new(EventKind::MouseUp).with_button(&b));
    }
    while let Some(k) = held.keys.pop() {
        evs.push(OSEvent::key(EventKind::KeyUp, &k, held.flags()));
    }
    evs
}
