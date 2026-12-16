//! Pointer lanes (`point/__init__.py`): a fast model that does the mouse
//! work for one instruction.
//!
//! The planner writes `point "Click the Search button"`. The brain hands the
//! instruction to the configured pointer, which watches the target app's
//! frames and returns ordinary command lines (move, click, double, drag,
//! scroll). Each line goes through the safety gate and the client like any
//! other. The Dexter pointer lives in the `rustfall-point` crate.

use std::future::Future;
use std::pin::Pin;

use crate::screen::FrameSource;

/// Runs one line the pointer returned; true when it ran.
pub type LineFuture<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
pub type Dispatch<'a> = dyn Fn(String) -> LineFuture<'a> + Send + Sync + 'a;
pub type ShouldStop<'a> = dyn Fn() -> bool + Send + Sync + 'a;
pub type PointFuture<'a> = Pin<Box<dyn Future<Output = PointResult> + Send + 'a>>;

/// Where a capture rectangle sits in the frame, in frame pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointResult {
    /// done | pressed (dry-run) | impossible | timeout | stopped | error
    pub status: String,
    pub detail: String,
    pub steps: u32,
    /// Request sent to step received.
    pub step_ms: Vec<f64>,
    /// As the server reports it.
    pub inference_ms: Vec<f64>,
    pub lines: Vec<String>,
    /// Connect, view, warmup and session.
    pub setup_ms: f64,
    /// Instruction to the first click-like line.
    pub first_press_ms: Option<f64>,
    pub capture: Option<Rect>,
}

impl PointResult {
    pub fn new(status: &str, detail: impl Into<String>) -> Self {
        Self {
            status: status.into(),
            detail: detail.into(),
            ..Self::default()
        }
    }

    pub fn summary(&self) -> String {
        let mut s = format!("pointer {}", self.status);
        if !self.detail.is_empty() {
            s += &format!(" ({})", self.detail);
        }
        if !self.step_ms.is_empty() {
            let o = sorted(&self.step_ms);
            s += &format!(
                ", {} steps, step median {:.0} ms, max {:.0} ms",
                self.steps,
                o[o.len() / 2],
                o[o.len() - 1]
            );
        }
        if !self.inference_ms.is_empty() {
            let o = sorted(&self.inference_ms);
            s += &format!(", inference median {:.0} ms", o[o.len() / 2]);
        }
        s += &format!(", setup {:.0} ms", self.setup_ms);
        if let Some(ms) = self.first_press_ms {
            s += &format!(", first press {ms:.0} ms");
        }
        s
    }
}

fn sorted(v: &[f64]) -> Vec<f64> {
    let mut o = v.to_vec();
    o.sort_by(f64::total_cmp);
    o
}

pub trait Pointer: Send + Sync {
    fn name(&self) -> &str;

    /// Run one instruction to done, impossible, timeout or a stop.
    ///
    /// `stop_after_press`: end with status "pressed" once the first click,
    /// double click, right click, drag or scroll line ran. Dry-run uses it:
    /// nothing changes on screen there, so the pointer would never see done.
    fn point<'a>(
        &'a self,
        instruction: &'a str,
        frames: &'a dyn FrameSource,
        dispatch: &'a Dispatch<'a>,
        should_stop: &'a ShouldStop<'a>,
        stop_after_press: bool,
    ) -> PointFuture<'a>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reads_like_the_python_one() {
        let mut r = PointResult::new("done", "");
        assert_eq!(r.summary(), "pointer done, setup 0 ms");
        r.steps = 3;
        r.step_ms = vec![30.0, 10.0, 20.4];
        r.inference_ms = vec![12.5, 12.5];
        r.setup_ms = 101.6;
        r.first_press_ms = Some(40.2);
        r.detail = "x".into();
        assert_eq!(
            r.summary(),
            "pointer done (x), 3 steps, step median 20 ms, max 30 ms, inference median 12 ms, setup 102 ms, first \
             press 40 ms"
        );
    }
}
