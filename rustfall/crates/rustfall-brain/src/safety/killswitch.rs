//! Kill switch: Esc twice within a second stops everything (`killswitch.py`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct KillSwitch {
    pub window_s: f64,
    last_esc: Mutex<Option<f64>>,
    stopped: AtomicBool,
    reason: Mutex<Option<String>>,
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl KillSwitch {
    pub fn new(window_s: f64) -> Self {
        Self {
            window_s,
            last_esc: Mutex::new(None),
            stopped: AtomicBool::new(false),
            reason: Mutex::new(None),
        }
    }

    /// Feed an Esc key-down at `t` seconds. True when this one triggers the stop.
    pub fn on_escape(&self, t: f64) -> bool {
        let mut last = self.last_esc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = *last
            && (0.0..=self.window_s).contains(&(t - prev))
        {
            *last = None;
            drop(last);
            self.trigger("Esc pressed twice");
            return true;
        }
        *last = Some(t);
        false
    }

    pub fn trigger(&self, reason: &str) {
        let mut r = self.reason.lock().unwrap_or_else(|e| e.into_inner());
        if !self.stopped.load(Ordering::SeqCst) {
            *r = Some(reason.to_string());
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> Option<String> {
        self.reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_twice_within_the_window_stops_once() {
        let k = KillSwitch::default();
        assert!(!k.on_escape(1.0));
        assert!(!k.on_escape(2.5));
        assert!(k.on_escape(3.0));
        assert!(k.stopped());
        k.trigger("later");
        assert_eq!(k.reason().as_deref(), Some("Esc pressed twice"));
    }
}
