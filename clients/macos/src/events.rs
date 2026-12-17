//! Planned events to the CGEvents the macOS input backend posts. Pure, so it
//! is tested on any OS; `mac::input` only creates and posts what this plans.
//!
//! Events posted to one process (background mode) skip the system's own
//! state: the target sees no held modifier unless each event carries its
//! flags, and no drag unless moves with a button down are drag events. So
//! the flags of the modifiers the agent holds go on every event, moves while
//! a button is down become drags, and a second press at the same point counts
//! as a double click (`click_state`), as the Swift client does.

use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;

use crate::keys::{Layout, modifier_flag};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Move,
    Down,
    Up,
    Drag,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// A mouse event at a global point (Quartz points, top-left origin).
    Mouse {
        kind: MouseKind,
        button: Button,
        x: f64,
        y: f64,
        click_state: i64,
        flags: u64,
    },
    Key {
        code: u16,
        down: bool,
        flags: u64,
    },
    /// Text as UTF-16 on a key event (down and up), no layout involved.
    Unicode {
        units: Vec<u16>,
        flags: u64,
    },
    /// Line-unit wheel: `dy` up positive, `dx` left positive (the brain's and
    /// the Swift client's convention).
    Scroll {
        dx: i32,
        dy: i32,
        x: f64,
        y: f64,
        flags: u64,
    },
    Sleep {
        ms: u64,
    },
}

/// What the poster keeps between batches: where the pointer went, which
/// buttons and modifiers are down, and the last press (for double clicks).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PostState {
    pub point: Option<(f64, f64)>,
    pub buttons: Vec<Button>,
    pub mods: Vec<(String, u64)>,
    last_down: Option<(Button, (f64, f64), i64)>,
}

impl PostState {
    pub fn flags(&self) -> u64 {
        self.mods.iter().fold(0, |f, (_, m)| f | m)
    }
}

/// A key event's flags: the held modifiers, the stroke's layer, and the key
/// itself while it goes down (a modifier's own down event carries its flag).
fn key_op(state: &mut PostState, layout: &Layout, key: &str, down: bool) -> Result<Op, String> {
    let stroke = layout.stroke(key)?;
    if let Some(m) = modifier_flag(key) {
        state.mods.retain(|(k, _)| k != key);
        if down {
            state.mods.push((key.to_string(), m));
        }
    }
    Ok(Op::Key {
        code: stroke.code,
        down,
        flags: state.flags() | stroke.flags,
    })
}

/// Plan the ops for `events`, updating `state`. An unknown key refuses the
/// whole batch before anything is posted (the caller plans on a copy).
pub fn ops(events: &[PlannedEvent], layout: &Layout, state: &mut PostState) -> Result<Vec<Op>, String> {
    let mut out = Vec::new();
    for e in events {
        let at = || state.point.ok_or("bad_command: no pointer position yet (move first)");
        match e {
            PlannedEvent::MouseMove { x, y } => {
                state.point = Some((*x, *y));
                let (kind, button) = match state.buttons.first() {
                    Some(b) => (MouseKind::Drag, *b),
                    None => (MouseKind::Move, Button::Left),
                };
                out.push(Op::Mouse {
                    kind,
                    button,
                    x: *x,
                    y: *y,
                    click_state: 0,
                    flags: state.flags(),
                });
            }
            PlannedEvent::MouseDown { button } => {
                let p = at()?;
                let click_state = match state.last_down {
                    Some((b, q, n)) if b == *button && q == p => n + 1,
                    _ => 1,
                };
                state.last_down = Some((*button, p, click_state));
                if !state.buttons.contains(button) {
                    state.buttons.push(*button);
                }
                out.push(Op::Mouse {
                    kind: MouseKind::Down,
                    button: *button,
                    x: p.0,
                    y: p.1,
                    click_state,
                    flags: state.flags(),
                });
            }
            PlannedEvent::MouseUp { button } => {
                let p = at()?;
                state.buttons.retain(|b| b != button);
                let click_state = match state.last_down {
                    Some((b, q, n)) if b == *button && q == p => n,
                    _ => 1,
                };
                out.push(Op::Mouse {
                    kind: MouseKind::Up,
                    button: *button,
                    x: p.0,
                    y: p.1,
                    click_state,
                    flags: state.flags(),
                });
            }
            PlannedEvent::Scroll { dx, dy } => {
                let p = at()?;
                let fit = |v: i64| i32::try_from(v).ok().filter(|v| v.abs() <= 10_000);
                let (Some(dx), Some(dy)) = (fit(*dx), fit(*dy)) else {
                    return Err("bad_command: scroll distance out of range".into());
                };
                out.push(Op::Scroll {
                    dx,
                    dy,
                    x: p.0,
                    y: p.1,
                    flags: state.flags(),
                });
            }
            PlannedEvent::KeyDown { key } => out.push(key_op(state, layout, key, true)?),
            PlannedEvent::KeyUp { key } => out.push(key_op(state, layout, key, false)?),
            PlannedEvent::Unicode { text } => {
                if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                    return Err("bad_command: control character in text".into());
                }
                // CGEventKeyboardSetUnicodeString takes at most 20 units per event.
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut start = 0;
                while start < units.len() {
                    let mut end = (start + 20).min(units.len());
                    // Never split a surrogate pair.
                    if end < units.len() && (0xD800..0xDC00).contains(&units[end - 1]) {
                        end -= 1;
                    }
                    out.push(Op::Unicode {
                        units: units[start..end].to_vec(),
                        flags: state.flags(),
                    });
                    start = end;
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Op::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::flag;

    #[test]
    fn a_click_a_double_click_and_a_drag() {
        let l = Layout::default();
        let mut s = PostState::default();
        let ev = [
            PlannedEvent::MouseMove { x: 10.0, y: 20.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        let o = ops(&ev, &l, &mut s).unwrap();
        let states: Vec<i64> = o
            .iter()
            .map(|op| match op {
                Op::Mouse { click_state, .. } => *click_state,
                _ => -1,
            })
            .collect();
        assert_eq!(states, [0, 1, 1, 2, 2]);
        let drag = [
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseMove { x: 50.0, y: 60.0 },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        let o = ops(&drag, &l, &mut s).unwrap();
        assert!(matches!(
            o[1],
            Op::Mouse {
                kind: MouseKind::Drag,
                x: 50.0,
                ..
            }
        ));
        assert!(matches!(
            o[2],
            Op::Mouse {
                kind: MouseKind::Up,
                x: 50.0,
                y: 60.0,
                click_state: 1,
                ..
            }
        ));
        assert!(s.buttons.is_empty());
        let mut fresh = PostState::default();
        assert!(ops(&[PlannedEvent::MouseDown { button: Button::Left }], &l, &mut fresh).is_err());
    }

    #[test]
    fn held_modifiers_ride_on_every_event() {
        let l = Layout::default();
        let mut s = PostState::default();
        let ev = [
            PlannedEvent::KeyDown { key: "cmd".into() },
            PlannedEvent::KeyDown { key: "c".into() },
            PlannedEvent::KeyUp { key: "c".into() },
            PlannedEvent::KeyUp { key: "cmd".into() },
            PlannedEvent::KeyDown { key: "c".into() },
        ];
        let o = ops(&ev, &l, &mut s).unwrap();
        let flags: Vec<u64> = o
            .iter()
            .map(|op| match op {
                Op::Key { flags, .. } => *flags,
                _ => 99,
            })
            .collect();
        assert_eq!(flags, [flag::COMMAND, flag::COMMAND, flag::COMMAND, 0, 0]);
        assert_eq!(
            o[1],
            Op::Key {
                code: 8,
                down: true,
                flags: flag::COMMAND
            }
        );
        assert!(ops(&[PlannedEvent::KeyDown { key: "hyper".into() }], &l, &mut s).is_err());
    }

    #[test]
    fn text_scroll_and_sleep() {
        let l = Layout::default();
        let mut s = PostState {
            point: Some((5.0, 6.0)),
            ..Default::default()
        };
        let long = "a".repeat(19) + "😀";
        let o = ops(
            &[
                PlannedEvent::Unicode { text: long },
                PlannedEvent::Scroll { dx: 1, dy: -3 },
                PlannedEvent::Sleep { ms: 7 },
            ],
            &l,
            &mut s,
        )
        .unwrap();
        match (&o[0], &o[1]) {
            (Op::Unicode { units: a, .. }, Op::Unicode { units: b, .. }) => {
                assert_eq!((a.len(), b.len()), (19, 2), "a surrogate pair is never split");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            o[2],
            Op::Scroll {
                dx: 1,
                dy: -3,
                x: 5.0,
                y: 6.0,
                flags: 0
            }
        );
        assert_eq!(o[3], Op::Sleep { ms: 7 });
        assert!(ops(&[PlannedEvent::Unicode { text: "\u{7}".into() }], &l, &mut s).is_err());
        assert!(ops(&[PlannedEvent::Scroll { dx: 0, dy: i64::MIN }], &l, &mut s).is_err());
    }
}
