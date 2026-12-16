//! Monotonic session clock and the per-action clocks (`clock.py`).
//!
//! The clocks for one action, in milliseconds:
//!
//! - observation: frame captured -> request sent
//! - transport: request sent -> response headers
//! - inference: response headers -> first token of this command's line
//! - dispatch: line complete -> OS event posted (includes the safety gate)
//! - app_response: event posted -> first changed frame after it
//! - feedback: that changed frame -> next planner request that includes it

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug)]
pub struct SessionClock {
    t0: Instant,
    t0_wall: f64,
}

impl Default for SessionClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionClock {
    pub fn new() -> Self {
        Self {
            t0: Instant::now(),
            t0_wall: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
        }
    }

    /// Seconds since the session started.
    pub fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    pub fn from_instant(&self, at: Instant) -> f64 {
        match at.checked_duration_since(self.t0) {
            Some(d) => d.as_secs_f64(),
            None => -self.t0.duration_since(at).as_secs_f64(),
        }
    }

    pub fn wall(&self, t: f64) -> f64 {
        self.t0_wall + t
    }
}

/// Python's `round(x, n)`: correctly rounded, as `{:.n}` formats it.
pub fn py_round(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// Python's `round((b - a) * 1000, 1)`.
pub fn ms(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    Some(py_round((b? - a?) * 1000.0, 1))
}

/// Session-clock marks (seconds) for one command.
#[derive(Clone, Debug, Default)]
pub struct ActionTiming {
    /// Identifies this timing while watchers fill in later marks.
    pub id: u64,
    pub turn: u32,
    pub index: u32,
    pub command: String,
    pub frame_t: Option<f64>,
    pub request_t: Option<f64>,
    pub headers_t: Option<f64>,
    pub line_start_t: Option<f64>,
    pub line_done_t: Option<f64>,
    pub dispatched_t: Option<f64>,
    pub app_response_t: Option<f64>,
    pub feedback_t: Option<f64>,
    pub extra: Map<String, Value>,
}

pub const CLOCKS: [(&str, &str); 8] = [
    ("observation", "obs"),
    ("transport", "net"),
    ("inference", "inf"),
    ("line", "line"),
    ("dispatch", "disp"),
    ("app_response", "app"),
    ("feedback", "fb"),
    ("total", "total"),
];

impl ActionTiming {
    pub fn clocks(&self) -> Vec<(&'static str, Option<f64>)> {
        let headers = self.headers_t.or(self.request_t);
        vec![
            ("observation", ms(self.frame_t, self.request_t)),
            ("transport", ms(self.request_t, self.headers_t)),
            ("inference", ms(headers, self.line_start_t)),
            ("dispatch", ms(self.line_done_t, self.dispatched_t)),
            ("app_response", ms(self.dispatched_t, self.app_response_t)),
            ("feedback", ms(self.app_response_t, self.feedback_t)),
            ("line", ms(self.line_start_t, self.line_done_t)),
            ("total", ms(self.frame_t, self.dispatched_t)),
        ]
    }

    pub fn clock(&self, name: &str) -> Option<f64> {
        self.clocks().into_iter().find(|(n, _)| *n == name).and_then(|(_, v)| v)
    }

    pub fn format(&self) -> String {
        let cells: Vec<String> = CLOCKS
            .iter()
            .map(|(name, short)| match self.clock(name) {
                None => format!("{short}=-"),
                Some(v) => format!("{short}={v:.0}"),
            })
            .collect();
        format!("{} ms", cells.join(" "))
    }

    pub fn flag(&self, key: &str) -> bool {
        self.extra.get(key).is_some_and(|v| v.as_bool().unwrap_or(!v.is_null()))
    }

    pub fn verdict(&self) -> &str {
        self.extra.get("verdict").and_then(Value::as_str).unwrap_or("")
    }

    pub fn to_value(&self) -> Value {
        let clocks: Map<String, Value> = self
            .clocks()
            .into_iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        json!({
            "turn": self.turn, "index": self.index, "command": self.command,
            "frame_t": self.frame_t, "request_t": self.request_t, "headers_t": self.headers_t,
            "line_start_t": self.line_start_t, "line_done_t": self.line_done_t,
            "dispatched_t": self.dispatched_t, "app_response_t": self.app_response_t,
            "feedback_t": self.feedback_t, "extra": self.extra, "clocks": clocks,
        })
    }
}

pub fn timing_table(timings: &[ActionTiming]) -> String {
    let mut head = format!("{:>5}  {:<34}", "#", "command");
    for (_, short) in CLOCKS {
        head.push_str(&format!("{short:>7}"));
    }
    let mut rows = vec![head.clone(), "-".repeat(head.chars().count())];
    for t in timings {
        let mut cells = String::new();
        for (name, _) in CLOCKS {
            let v = t.clock(name).map_or("-".to_string(), |v| format!("{v:.0}"));
            cells.push_str(&format!("{v:>7}"));
        }
        let cmd = if t.command.chars().count() <= 34 {
            t.command.clone()
        } else {
            format!("{}...", t.command.chars().take(31).collect::<String>())
        };
        rows.push(format!("{}.{:<3}  {cmd:<34}{cells}", t.turn, t.index));
    }
    rows.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_and_table() {
        let t = ActionTiming {
            turn: 1,
            index: 2,
            command: "click 10 10".into(),
            frame_t: Some(1.0),
            request_t: Some(1.1),
            headers_t: None,
            line_start_t: Some(1.5),
            line_done_t: Some(1.6),
            dispatched_t: Some(1.65),
            ..Default::default()
        };
        assert_eq!(t.clock("observation"), Some(100.0));
        assert_eq!(t.clock("inference"), Some(400.0));
        assert_eq!(t.clock("app_response"), None);
        assert_eq!(
            t.format(),
            "obs=100 net=- inf=400 line=100 disp=50 app=- fb=- total=650 ms"
        );
        let table = timing_table(&[t]);
        assert!(table.contains("1.2    click 10 10"));
        assert!(table.lines().next().unwrap().ends_with("  total"));
    }
}
