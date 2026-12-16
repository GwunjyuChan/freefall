//! Screenshot pixels <-> global display points (`act/mapping.py`).
//!
//! The model sees a downscaled screenshot of one display. Input wants global
//! points: origin at the main display's top-left, Y down, other displays
//! offset by their origin (which can be negative). Retina maps to points.

use crate::screen::{DisplayGeometry, ScreenFrame};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mapping {
    pub shot_w: u32,
    pub shot_h: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    pub display_id: i64,
}

/// Python's `round(x, 1)`.
pub fn round1(x: f64) -> f64 {
    crate::clock::py_round(x, 1)
}

impl Mapping {
    pub fn for_frame(frame: &ScreenFrame) -> Self {
        let (w, h) = (frame.width(), frame.height());
        let d = frame
            .display
            .unwrap_or_else(|| DisplayGeometry::new(0, 0.0, 0.0, f64::from(w), f64::from(h), 1.0));
        Self {
            shot_w: w,
            shot_h: h,
            origin_x: d.x,
            origin_y: d.y,
            width_pt: d.width_pt,
            height_pt: d.height_pt,
            display_id: d.display_id,
        }
    }

    pub fn to_global(&self, x: f64, y: f64) -> (f64, f64) {
        let (w, h) = (f64::from(self.shot_w), f64::from(self.shot_h));
        let x = x.max(0.0).min(w - 1.0);
        let y = y.max(0.0).min(h - 1.0);
        let gx = self.origin_x + (x + 0.5) * self.width_pt / w;
        let gy = self.origin_y + (y + 0.5) * self.height_pt / h;
        (round1(gx), round1(gy))
    }

    /// Global point -> screenshot pixel, or None when it is not on this display.
    pub fn to_shot(&self, gx: f64, gy: f64) -> Option<(i64, i64)> {
        let (lx, ly) = (gx - self.origin_x, gy - self.origin_y);
        if !(0.0 <= lx && lx < self.width_pt && 0.0 <= ly && ly < self.height_pt) {
            return None;
        }
        Some((
            (lx * f64::from(self.shot_w) / self.width_pt) as i64,
            (ly * f64::from(self.shot_h) / self.height_pt) as i64,
        ))
    }

    pub fn scale_delta(&self, dx: f64, dy: f64) -> (f64, f64) {
        (
            dx * self.width_pt / f64::from(self.shot_w),
            dy * self.height_pt / f64::from(self.shot_h),
        )
    }
}
