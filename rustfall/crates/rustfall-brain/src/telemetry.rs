//! Local-only JSONL log of timings and events (`telemetry.py`). Nothing ever
//! leaves the machine. One file per session; each line has `t` (session
//! seconds), `type` and fields. Typed text is stored, so the folder is private.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::clock::SessionClock;

pub struct Telemetry {
    pub clock: SessionClock,
    pub session_id: String,
    pub path: Option<PathBuf>,
    file: Mutex<Option<File>>,
}

/// `YYYYmmdd-HHMMSS-xxxxxx` in UTC, like the Python session ids (which use local time).
pub fn new_session_id() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(days as i64);
    let hex = &crate::decide::remote::uuid4().replace('-', "")[..6];
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{hex}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 -> (year, month, day).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(()); // an existing folder keeps the mode its owner gave it
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

impl Telemetry {
    /// A log that writes nothing.
    pub fn disabled(clock: SessionClock) -> Self {
        Self {
            clock,
            session_id: new_session_id(),
            path: None,
            file: Mutex::new(None),
        }
    }

    pub fn open(runs_dir: &Path, clock: SessionClock, session_id: Option<String>) -> std::io::Result<Self> {
        let session_id = session_id.unwrap_or_else(new_session_id);
        private_dir(runs_dir)?;
        let path = runs_dir.join(format!("{session_id}.jsonl"));
        let mut o = OpenOptions::new();
        o.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let file = o.open(&path)?;
        Ok(Self {
            clock,
            session_id,
            path: Some(path),
            file: Mutex::new(Some(file)),
        })
    }

    pub fn event(&self, type_: &str, fields: Value) {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let Some(f) = guard.as_mut() else { return };
        let mut rec = Map::new();
        rec.insert("t".into(), json!(crate::clock::py_round(self.clock.now(), 4)));
        rec.insert("type".into(), json!(type_));
        if let Value::Object(m) = fields {
            rec.extend(m);
        }
        let _ = writeln!(f, "{}", crate::decide::structured::py_dumps(&Value::Object(rec)));
        let _ = f.flush();
    }

    pub fn enabled(&self) -> bool {
        self.file.lock().map(|f| f.is_some()).unwrap_or(false)
    }

    pub fn close(&self) {
        *self.file.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// A run record that cannot be read (`RunRecordError`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunRecordError {
    pub line: usize,
    pub message: &'static str,
    /// The last line has no newline: a write the run never finished.
    pub unterminated: bool,
}

impl std::fmt::Display for RunRecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Every event of a run log in order, then the error that stopped reading,
/// if one did (`iter_run`): a half-written last line can still show the
/// records before it.
pub fn read_run(bytes: &[u8]) -> (Vec<Map<String, Value>>, Option<RunRecordError>) {
    let mut events = Vec::new();
    let mut rest = bytes;
    let mut lineno = 0;
    while !rest.is_empty() {
        lineno += 1;
        let end = rest.iter().position(|&b| b == b'\n').map_or(rest.len(), |i| i + 1);
        let mut row = &rest[..end];
        rest = &rest[end..];
        // Windows PowerShell may put a BOM before the file, never before each record.
        if lineno == 1 {
            row = row.strip_prefix(b"\xef\xbb\xbf").unwrap_or(row);
        }
        if row.trim_ascii().is_empty() {
            continue;
        }
        let unterminated = !row.ends_with(b"\n");
        let err = |message, unterminated| RunRecordError {
            line: lineno,
            message,
            unterminated,
        };
        let line = match std::str::from_utf8(row) {
            Ok(l) => l,
            // A multi-byte character cut at the end of the file.
            Err(e) => {
                return (
                    events,
                    Some(err("invalid UTF-8", unterminated && e.error_len().is_none())),
                );
            }
        };
        match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(m)) if m.get("type").is_some_and(Value::is_string) => events.push(m),
            Ok(_) => return (events, Some(err("expected an event object with a string type", false))),
            Err(_) => return (events, Some(err("invalid JSON record", unterminated))),
        }
    }
    (events, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_private_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let t = Telemetry::open(&runs, SessionClock::new(), Some("s1".into())).unwrap();
        t.event("turn", json!({"turn": 1, "text": "é"}));
        t.close();
        t.event("ignored", json!({}));
        let text = std::fs::read_to_string(runs.join("s1.jsonl")).unwrap();
        let rows: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["type"], "turn");
        assert_eq!(rows[0]["text"], "é");
        assert!(text.contains("\\u00e9"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&runs).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(
                std::fs::metadata(runs.join("s1.jsonl")).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn session_ids_look_like_python() {
        let id = new_session_id();
        assert_eq!(id.len(), 22, "{id}");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_803), (2026, 12, 16));
    }
}
