//! Screen frames as the brain sees them, and the ring they arrive in
//! (`types.py` Frame / DisplayGeometry, `capture/ring.py`).

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value};

/// Where a captured display sits in global screen space. The main display
/// starts at (0, 0) and Y grows downward. Quartz points on macOS, physical
/// pixels on Windows (scale 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayGeometry {
    pub display_id: i64,
    pub x: f64,
    pub y: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    pub scale: f64,
    pub is_main: bool,
}

impl DisplayGeometry {
    pub fn new(display_id: i64, x: f64, y: f64, width_pt: f64, height_pt: f64, scale: f64) -> Self {
        Self {
            display_id,
            x,
            y,
            width_pt,
            height_pt,
            scale,
            is_main: true,
        }
    }
}

/// One captured frame: the JPEG the model sees plus when and where it was taken.
#[derive(Clone, Debug)]
pub struct ScreenFrame {
    pub image: rustfall_llm::Frame,
    /// Session clock seconds at capture.
    pub t: f64,
    pub seq: u64,
    pub display: Option<DisplayGeometry>,
    /// Passed the change gate.
    pub changed: bool,
    /// Change score against the previous kept frame (0..255).
    pub diff: f64,
    /// e.g. "screen 1 of 2 (cursor here)".
    pub label: String,
    /// What a client says about the frame: `captured`, `changed_rect`,
    /// `windows`, `verified_t`.
    pub meta: Map<String, Value>,
}

impl ScreenFrame {
    pub fn new(image: rustfall_llm::Frame, t: f64) -> Self {
        Self {
            image,
            t,
            seq: 0,
            display: None,
            changed: true,
            diff: 0.0,
            label: String::new(),
            meta: Map::new(),
        }
    }

    pub fn width(&self) -> u32 {
        self.image.width
    }

    pub fn height(&self) -> u32 {
        self.image.height
    }

    fn meta_f64(&self, key: &str) -> Option<f64> {
        match self.meta.get(key) {
            Some(Value::Number(n)) => n.as_f64(),
            _ => None,
        }
    }

    /// When the client captured the pixels, on the client's own clock.
    pub fn captured(&self) -> Option<f64> {
        self.meta_f64("captured")
    }

    pub fn verified_t(&self) -> Option<f64> {
        self.meta_f64("verified_t")
    }
}

pub type FrameFuture<'a> = Pin<Box<dyn Future<Output = Option<Arc<ScreenFrame>>> + Send + 'a>>;

/// Where the brain reads frames from.
pub trait FrameSource: Send + Sync {
    /// The newest `n` frames, oldest first.
    fn latest(&self, n: usize) -> Vec<Arc<ScreenFrame>>;
    fn newest(&self) -> Option<Arc<ScreenFrame>>;
    fn wait_first(&self, timeout: Duration) -> FrameFuture<'_>;
    /// First frame marked changed that shows the screen after an action at
    /// session time `t` (or, with `client_t`, after the client posted it).
    fn wait_change_after(&self, t: f64, timeout: Duration, client_t: Option<f64>) -> FrameFuture<'_>;
    /// How many frames marked changed were pushed (never ties, unlike times).
    fn changes(&self) -> Option<u64> {
        None
    }
    /// The newest frame's sequence number.
    fn seq(&self) -> Option<u64> {
        None
    }
}

/// Is the frame captured after the input? With the client's post time and
/// the frame's own `captured` (same clock), that decides; otherwise session time.
pub fn shows_after(f: &ScreenFrame, t: f64, client_t: Option<f64>) -> bool {
    match (client_t, f.captured()) {
        (Some(c), Some(captured)) => captured > c,
        _ => f.t > t,
    }
}

struct RingState {
    frames: VecDeque<Arc<ScreenFrame>>,
    seq: u64,
    last_changed_t: Option<f64>,
    changes: u64,
}

/// Thread-safe ring of the newest frames.
pub struct FrameRing {
    size: usize,
    state: Mutex<RingState>,
    poll: Duration,
}

impl Default for FrameRing {
    fn default() -> Self {
        Self::new(8)
    }
}

impl FrameRing {
    pub fn new(size: usize) -> Self {
        Self {
            size: size.max(1),
            state: Mutex::new(RingState {
                frames: VecDeque::new(),
                seq: 0,
                last_changed_t: None,
                changes: 0,
            }),
            poll: Duration::from_millis(15),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RingState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Add a frame; it gets the next sequence number unless `seq` is given.
    pub fn push(&self, mut frame: ScreenFrame, seq: Option<u64>) -> Arc<ScreenFrame> {
        let mut s = self.lock();
        s.seq = seq.unwrap_or(s.seq + 1);
        frame.seq = s.seq;
        if frame.changed {
            s.last_changed_t = Some(frame.t);
            s.changes += 1;
        }
        let frame = Arc::new(frame);
        if s.frames.len() == self.size {
            s.frames.pop_front();
        }
        s.frames.push_back(frame.clone());
        frame
    }

    pub fn last_changed_t(&self) -> Option<f64> {
        self.lock().last_changed_t
    }

    /// First kept frame marked changed with capture time after `t`.
    pub fn changed_after(&self, t: f64) -> Option<Arc<ScreenFrame>> {
        self.find(|f| f.changed && f.t > t)
    }

    fn find(&self, pred: impl Fn(&ScreenFrame) -> bool) -> Option<Arc<ScreenFrame>> {
        self.lock().frames.iter().find(|f| pred(f)).cloned()
    }

    /// Change the metadata of the kept frame with sequence number `seq`
    /// (a client's `media.frame.meta`). False when it is no longer kept.
    pub fn update_meta(&self, seq: u64, f: impl FnOnce(&mut Map<String, Value>)) -> bool {
        let mut s = self.lock();
        let Some(slot) = s.frames.iter_mut().find(|x| x.seq == seq) else {
            return false;
        };
        let mut frame = ScreenFrame::clone(slot);
        f(&mut frame.meta);
        *slot = Arc::new(frame);
        true
    }

    pub async fn wait_for(&self, pred: impl Fn(&ScreenFrame) -> bool, timeout: Duration) -> Option<Arc<ScreenFrame>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(f) = self.find(&pred) {
                return Some(f);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            tokio::time::sleep(self.poll.min(deadline - now)).await;
        }
    }
}

impl FrameSource for FrameRing {
    fn latest(&self, n: usize) -> Vec<Arc<ScreenFrame>> {
        let s = self.lock();
        let skip = s.frames.len().saturating_sub(n);
        s.frames.iter().skip(skip).cloned().collect()
    }

    fn newest(&self) -> Option<Arc<ScreenFrame>> {
        self.lock().frames.back().cloned()
    }

    fn wait_first(&self, timeout: Duration) -> FrameFuture<'_> {
        Box::pin(self.wait_for(|_| true, timeout))
    }

    fn wait_change_after(&self, t: f64, timeout: Duration, client_t: Option<f64>) -> FrameFuture<'_> {
        Box::pin(self.wait_for(move |f| f.changed && shows_after(f, t, client_t), timeout))
    }

    fn changes(&self) -> Option<u64> {
        Some(self.lock().changes)
    }

    fn seq(&self) -> Option<u64> {
        Some(self.lock().seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(t: f64, changed: bool) -> ScreenFrame {
        let image = rustfall_llm::Frame {
            jpeg: Arc::new(vec![0xff, 0xd8]),
            width: 100,
            height: 50,
        };
        ScreenFrame {
            changed,
            ..ScreenFrame::new(image, t)
        }
    }

    #[test]
    fn ring_keeps_the_newest_and_counts_changes() {
        let ring = FrameRing::new(2);
        ring.push(frame(0.1, true), None);
        ring.push(frame(0.2, false), None);
        let f = ring.push(frame(0.3, true), None);
        assert_eq!(f.seq, 3);
        assert_eq!(ring.latest(5).iter().map(|f| f.seq).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(ring.latest(0).len(), 0);
        assert_eq!(ring.changes(), Some(2));
        assert_eq!(ring.changed_after(0.2).unwrap().seq, 3);
        assert_eq!(ring.push(frame(0.4, false), Some(10)).seq, 10);
    }

    #[tokio::test]
    async fn waits_for_a_change_by_client_capture_time() {
        let ring = FrameRing::default();
        let mut f = frame(5.0, true);
        f.meta.insert("captured".into(), serde_json::json!(1.0));
        ring.push(f, None);
        // Arrived late, but captured before the client posted the input.
        assert!(
            ring.wait_change_after(1.0, Duration::from_millis(20), Some(2.0))
                .await
                .is_none()
        );
        assert!(
            ring.wait_change_after(1.0, Duration::from_millis(20), None)
                .await
                .is_some()
        );
        assert!(
            ring.wait_change_after(1.0, Duration::from_millis(20), Some(0.5))
                .await
                .is_some()
        );
    }
}
