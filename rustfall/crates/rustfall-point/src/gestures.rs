//! Dexter step rows to Freefall command lines (`point/gestures.py`, pure).
//!
//! A Dexter step is a few mouse rows 33 ms apart, all aimed at one cursor
//! target: (x, y) in 0..1 of the capture, left and right button levels, and
//! a scroll level. The model picks one gesture per step (move, hold, click,
//! double click, right click, scroll up, scroll down); [`classify`] reads it
//! back from the rows. [`Lane`] turns gestures into ordinary Freefall lines
//! (`move`, `click`, `double`, `click X Y right`, `scroll`, `drag`), so they
//! go through the same safety gate, modes and client executor as any
//! planner line.
//!
//! A hold is never sent as a raw button press. It is remembered and sent as
//! one `drag X1 Y1 X2 Y2` when Dexter lets go (or a `click` when it did not
//! move), so a run that stops mid-hold leaves no button down.

use rustfall_brain::point::Rect;

use crate::wire::Row;

/// Smaller moves are not worth a command.
pub const MOVE_MIN_PX: i64 = 3;
/// A hold released closer than this is a click.
pub const DRAG_MIN_PX: i64 = 4;
/// One wheel line in Freefall's scroll grammar.
pub const SCROLL_PX: i64 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Move,
    Hold,
    Release,
    Click,
    Double,
    Right,
    Scroll,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Move => "move",
            Kind::Hold => "hold",
            Kind::Release => "release",
            Kind::Click => "click",
            Kind::Double => "double",
            Kind::Right => "right",
            Kind::Scroll => "scroll",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gesture {
    pub kind: Kind,
    /// 0..1 of the capture.
    pub x: f64,
    pub y: f64,
    /// Scroll: + up, - down (wheel lines).
    pub ticks: i64,
}

/// The gesture one step's rows perform, given whether left was held before.
pub fn classify(rows: &[Row], held: bool, button_threshold: f64, scroll_threshold: f64, scroll_gain: f64) -> Gesture {
    let last = rows[rows.len() - 1];
    let (x, y) = (last[0], last[1]);
    let g = |kind, ticks| Gesture { kind, x, y, ticks };
    let left: Vec<bool> = rows.iter().map(|r| r[2] > button_threshold).collect();
    if rows.iter().any(|r| r[3] > button_threshold) {
        return g(Kind::Right, 0);
    }
    let scroll = rows
        .iter()
        .filter(|r| r[4].abs() >= scroll_threshold)
        .map(|r| r[4])
        .sum::<f64>()
        * scroll_gain;
    if scroll != 0.0 {
        // int() truncates toward zero; a scroll under one line is still one.
        let mut ticks = scroll.trunc() as i64;
        if ticks == 0 {
            ticks = if scroll > 0.0 { 1 } else { -1 };
        }
        return g(Kind::Scroll, ticks);
    }
    let presses = pressed(held, &left);
    if presses >= 2 {
        return g(Kind::Double, 0);
    }
    if left.iter().all(|&b| b) {
        return g(Kind::Hold, 0);
    }
    if held {
        return g(Kind::Release, 0);
    }
    if left[0] || presses > 0 {
        return g(Kind::Click, 0);
    }
    g(Kind::Move, 0)
}

/// Rising edges in `down`, with `before` the level ahead of it.
fn pressed(before: bool, down: &[bool]) -> usize {
    let mut prev = before;
    let mut n = 0;
    for &now in down {
        if now && !prev {
            n += 1;
        }
        prev = now;
    }
    n
}

/// 0..1 of the capture to frame pixels (Dexter's own client's rule; Python
/// rounds half to even).
pub fn to_px(x: f64, y: f64, capture: Rect) -> (i64, i64) {
    let px = (capture.x as f64 + x.clamp(0.0, 1.0) * capture.w as f64).round_ties_even() as i64;
    let py = (capture.y as f64 + y.clamp(0.0, 1.0) * capture.h as f64).round_ties_even() as i64;
    (px.min(capture.x + capture.w - 1), py.min(capture.y + capture.h - 1))
}

/// Gesture to command lines, with the hold and last-commanded-point state.
#[derive(Clone, Debug, Default)]
pub struct Lane {
    pub capture: Rect,
    /// Last commanded point, frame px.
    pub cursor: Option<(i64, i64)>,
    pub hold_from: Option<(i64, i64)>,
    pub sent: Vec<String>,
}

impl Lane {
    pub fn new(capture: Rect, cursor: Option<(i64, i64)>) -> Self {
        Self {
            capture,
            cursor,
            hold_from: None,
            sent: Vec::new(),
        }
    }

    pub fn held(&self) -> bool {
        self.hold_from.is_some()
    }

    pub fn lines(&mut self, g: Gesture) -> Vec<String> {
        let (x, y) = to_px(g.x, g.y, self.capture);
        let mut out = Vec::new();
        match g.kind {
            Kind::Hold => {
                if self.hold_from.is_none() {
                    self.hold_from = Some((x, y));
                }
            }
            Kind::Release => {
                let (sx, sy) = self.hold_from.take().unwrap_or((x, y));
                if (sx - x).abs() + (sy - y).abs() < DRAG_MIN_PX {
                    out.push(format!("click {sx} {sy}"));
                } else {
                    out.push(format!("drag {sx} {sy} {x} {y}"));
                }
            }
            // Any other gesture while a hold is pending: Dexter changed its
            // mind. Drop the hold (nothing was pressed) and do the gesture.
            _ => self.hold_from = None,
        }
        match g.kind {
            Kind::Click => out.push(format!("click {x} {y}")),
            Kind::Double => out.push(format!("double {x} {y}")),
            Kind::Right => out.push(format!("click {x} {y} right")),
            Kind::Scroll => out.push(format!("scroll {x} {y} 0 {}", -g.ticks * SCROLL_PX)),
            Kind::Move => {
                let far = self
                    .cursor
                    .is_none_or(|(lx, ly)| (lx - x).abs() + (ly - y).abs() >= MOVE_MIN_PX);
                if far {
                    out.push(format!("move {x} {y}"));
                    // Only a sent move changes where the pointer really is; a
                    // dropped step stays measured from the last one sent.
                    self.cursor = Some((x, y));
                }
            }
            _ => self.cursor = Some((x, y)),
        }
        self.sent.extend(out.iter().cloned());
        out
    }
}

/// A double click: wait for the whole step before asking again.
pub fn presses_twice(rows: &[Row], threshold: f64) -> bool {
    [2, 3].into_iter().any(|col| {
        let down: Vec<bool> = rows.iter().map(|r| r[col] >= threshold).collect();
        pressed(false, &down) >= 2
    })
}
