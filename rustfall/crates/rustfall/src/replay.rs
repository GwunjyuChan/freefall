//! `rustfall replay`: print a recorded run (JSONL) with its timing table,
//! like `freefall replay`. Reads Rustfall's and the Python brain's logs.

use std::path::{Path, PathBuf};

use rustfall_brain::clock::{ActionTiming, timing_table};
use rustfall_brain::telemetry::read_run;
use rustfall_config::i18n::Lang;
use rustfall_llm::ws::py_str;
use serde_json::{Map, Value};

/// What replay prints, and its exit code.
#[derive(Debug, Default, PartialEq)]
pub struct Output {
    pub stdout: Vec<String>,
    pub stderr: Vec<String>,
    pub code: u8,
}

/// The newest `*.jsonl` file of a folder (by modification time, then name).
fn latest(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (meta.modified().ok(), e.file_name(), e.path()))
        })
        .max_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)))
        .map(|(_, _, p)| p)
}

/// `exc.strerror`: the OS text without Rust's " (os error N)".
fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// `str.splitlines()`: every line boundary Python knows.
fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let boundary = matches!(
            c,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        out.push(&s[start..i]);
        let mut next = i + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
            chars.next();
            next += 1;
        }
        start = next;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn get_str(ev: &Map<String, Value>, key: &str) -> String {
    py_str(ev.get(key).unwrap_or(&Value::Null))
}

fn num(ev: &Map<String, Value>, key: &str) -> f64 {
    ev.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn opt(ev: &Map<String, Value>, key: &str) -> Option<f64> {
    ev.get(key).and_then(Value::as_f64)
}

fn timing(ev: &Map<String, Value>) -> ActionTiming {
    let int = |k: &str| ev.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
    ActionTiming {
        turn: int("turn"),
        index: int("index"),
        command: ev.get("command").and_then(Value::as_str).unwrap_or("").to_string(),
        frame_t: opt(ev, "frame_t"),
        request_t: opt(ev, "request_t"),
        headers_t: opt(ev, "headers_t"),
        line_start_t: opt(ev, "line_start_t"),
        line_done_t: opt(ev, "line_done_t"),
        dispatched_t: opt(ev, "dispatched_t"),
        app_response_t: opt(ev, "app_response_t"),
        feedback_t: opt(ev, "feedback_t"),
        ..Default::default()
    }
}

/// Replay `run` (a file, or a folder whose newest log is shown).
pub fn replay(run: &Path, lang: Lang) -> Output {
    let mut out = Output::default();
    let mut path = run.to_path_buf();
    if path.is_dir() {
        match latest(&path) {
            Some(p) => path = p,
            None => {
                let shown = path.display();
                out.stdout
                    .push(lang.pick(format!("no runs in {shown}"), format!("{shown} 里没有运行记录")));
                out.code = 1;
                return out;
            }
        }
    }
    let shown = path.display().to_string();
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            let why = strerror(&e);
            out.stderr.push(lang.pick(
                format!("cannot replay {shown}: {why}"),
                format!("无法回放 {shown}：{why}"),
            ));
            out.code = 1;
            return out;
        }
    };
    let (events, error) = read_run(&bytes);
    let mut incomplete = false;
    if let Some(e) = error {
        if !e.unterminated || events.is_empty() {
            out.stderr
                .push(lang.pick(format!("cannot replay {shown}: {e}"), format!("无法回放 {shown}：{e}")));
            out.code = 1;
            return out;
        }
        incomplete = true;
        out.stderr.push(lang.pick(
            format!("warning: {shown}: {e} at the end of the log; showing complete records only"),
            format!("警告：{shown}：日志末尾 {e}；只显示完整的记录"),
        ));
    }
    let mut timings = Vec::new();
    out.stdout.push(format!("replay {shown}"));
    for ev in &events {
        match ev["type"].as_str().unwrap_or("") {
            "session" => out.stdout.push(format!(
                "session: provider={} decider={} live={}",
                get_str(ev, "provider"),
                get_str(ev, "decider"),
                get_str(ev, "live")
            )),
            "turn" => out.stdout.push(format!(
                "[{:7.3}] turn {} frame #{}",
                num(ev, "t"),
                get_str(ev, "turn"),
                get_str(ev, "frame_seq")
            )),
            "turn_done" => {
                let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                for line in splitlines(text) {
                    if !rustfall_brain::commands::text::py_strip(line).is_empty() {
                        out.stdout.push(format!("           | {line}"));
                    }
                }
            }
            "timing" => timings.push(timing(ev)),
            "run_done" => {
                let summary = ev.get("summary").map_or(String::new(), py_str);
                out.stdout
                    .push(format!("[{:7.3}] {}: {summary}", num(ev, "t"), get_str(ev, "status")));
            }
            _ => {}
        }
    }
    if !timings.is_empty() {
        out.stdout.push(format!("\n{}", timing_table(&timings)));
    }
    out.code = u8::from(incomplete);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_like_python() {
        assert_eq!(
            splitlines("a\r\nb\rc\n\nd\u{2028}e\n"),
            vec!["a", "b", "c", "", "d", "e"]
        );
        assert_eq!(splitlines(""), Vec::<&str>::new());
    }

    #[test]
    fn strerror_drops_the_os_error_number() {
        let e = std::io::Error::from_raw_os_error(2);
        assert!(!strerror(&e).contains("os error"));
    }
}
