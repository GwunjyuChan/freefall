//! Per-app notes (`app_notes.py`): short instructions the user wants
//! followed in one app only.
//!
//! "In Mail, sign emails with 'Best, Sam'" reaches the model only while Mail
//! is the session's target app or the frontmost app the client reports, and
//! never in any other app. Notes are the user's own words, kept in one
//! owner-only JSON file in the data folder (~/.freefall/app-notes.json),
//! shared with the Python brain. They are capped so they cannot crowd the
//! prompt, and they never change the safety rules: the prompt says so, and
//! the gate, confirmations and modes do not read them at all.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::commands::text::{printable, py_strip};

pub const FILE_NAME: &str = "app-notes.json";
pub const MAX_APPS: usize = 10;
/// Per app.
pub const MAX_LINES: usize = 5;
/// Per line.
pub const MAX_CHARS: usize = 200;
pub const MAX_APP_NAME: usize = 256;
/// How long a writer waits for another one.
pub const LOCK_WAIT: Duration = Duration::from_secs(10);
/// Windows: another program can hold the notes file open for a moment (a
/// reader, a virus scan); renaming over it or deleting it is retried then.
const SHARING_RETRY_MS: [u64; 5] = [1, 4, 16, 32, 64];

/// A note or app name the store refuses, or a file it will not overwrite.
#[derive(Clone, Debug, PartialEq)]
pub struct AppNotesError(pub String);

impl std::fmt::Display for AppNotesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AppNotesError {}

fn err(m: impl Into<String>) -> AppNotesError {
    AppNotesError(m.into())
}

/// How app names are compared: case, spaces and a trailing .app or .exe do
/// not matter ("Mail", "mail.app"). Matching is exact otherwise, so notes for
/// "Mail" never reach "Mailspring".
pub fn app_key(name: &str) -> String {
    let mut key = py_strip(name).to_lowercase();
    for suffix in [".app", ".exe"] {
        if let Some(k) = key.strip_suffix(suffix) {
            key = k.to_string();
        }
    }
    py_strip(&key).to_string()
}

/// The name macOS shows for a running app that `app` names only by its
/// bundle ("Mail" typed, "Mail.app" running, shown as "Courrier" on a French
/// Mac), or None. `running`: (bundle file name, shown name) pairs.
pub fn shown_name_hint(app: &str, running: &[(String, String)]) -> Option<String> {
    let key = app_key(app);
    running
        .iter()
        .find(|(bundle, shown)| !key.is_empty() && app_key(bundle) == key && app_key(shown) != key)
        .map(|(_, shown)| shown.clone())
}

fn check_app(name: &str) -> Result<String, AppNotesError> {
    if app_key(name).is_empty() {
        return Err(err("app name is empty"));
    }
    let name = py_strip(name);
    if name.chars().count() > MAX_APP_NAME || !printable(name) {
        return Err(err(format!(
            "app name must be printable and at most {MAX_APP_NAME} characters"
        )));
    }
    Ok(name.to_string())
}

fn check_line(line: &str) -> Result<String, AppNotesError> {
    let line = py_strip(line);
    if line.is_empty() {
        return Err(err("note is empty"));
    }
    if !printable(line) {
        return Err(err("a note is one line of plain text"));
    }
    if line.chars().count() > MAX_CHARS {
        return Err(err(format!("a note is at most {MAX_CHARS} characters")));
    }
    Ok(line.to_string())
}

/// Notes by app, in the order the apps were first added.
pub type Notes = Vec<(String, Vec<String>)>;

/// Run `op`, retrying when Windows says another program has the file open.
fn while_shared<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for ms in SHARING_RETRY_MS {
        match op() {
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(ms));
            }
            other => return other,
        }
    }
    op()
}

pub struct AppNotes {
    pub path: PathBuf,
}

impl AppNotes {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self::new(data_dir.join(FILE_NAME))
    }

    fn unreadable(&self, why: impl std::fmt::Display) -> AppNotesError {
        err(format!("cannot read {}: {why}", self.path.display()))
    }

    /// The stored notes; an error when the file is unreadable.
    fn read(&self) -> Result<Notes, AppNotesError> {
        let text = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(self.unreadable(e)),
        };
        let raw: Value = serde_json::from_slice(&text).map_err(|e| self.unreadable(e))?;
        let Some(apps) = raw.get("apps").and_then(Value::as_object) else {
            return Err(self.unreadable("no apps table"));
        };
        match raw.get("version") {
            None => {}
            Some(v) if v.as_i64() == Some(1) && v.is_i64() => {}
            Some(_) => return Err(self.unreadable("unsupported app-notes version")),
        }
        // The file can be edited by hand: keep only what the caps allow.
        let mut out: Notes = Vec::new();
        for (name, lines) in apps {
            let Some(lines) = lines.as_array() else { continue };
            if out.len() >= MAX_APPS {
                continue;
            }
            let Ok(name) = check_app(name) else { continue };
            let kept: Vec<String> = lines
                .iter()
                .filter_map(|l| check_line(l.as_str()?).ok())
                .take(MAX_LINES)
                .collect();
            if kept.is_empty() {
                continue;
            }
            // Python keeps one entry per stripped name: a later one replaces it in place.
            match out.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = kept,
                None => out.push((name, kept)),
            }
        }
        Ok(out)
    }

    pub fn all(&self) -> Result<Notes, AppNotesError> {
        self.read()
    }

    /// (stored app name, its notes) for `name`, or None. Never fails: a
    /// broken file means no notes, not a failed task.
    pub fn for_app(&self, name: Option<&str>) -> Option<(String, Vec<String>)> {
        let key = app_key(name?);
        if key.is_empty() {
            return None;
        }
        self.read().ok()?.into_iter().find(|(app, _)| app_key(app) == key)
    }

    /// One writer at a time (the app and a terminal can both change notes):
    /// an exclusive lock on a lock file next to the notes for the whole
    /// read-modify-write. Writes go through a unique temp file and an atomic
    /// replace, so a reader never sees half a file.
    fn locked<T>(&self, f: impl FnOnce() -> Result<T, AppNotesError>) -> Result<T, AppNotesError> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        // Private like the rest of the data folder (tasks, control endpoint).
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir).map_err(|e| err(e.to_string()))?;
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(".lock");
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let lock: File = opts.open(dir.join(name)).map_err(|e| err(e.to_string()))?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(err("another program kept the per-app notes locked; try again"));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(err(e.to_string())),
            }
        }
        let out = f();
        let _ = lock.unlock();
        out
    }

    /// Replace the file atomically. Call with the lock held.
    fn write(&self, notes: &Notes) -> Result<(), AppNotesError> {
        if notes.is_empty() {
            return self.unlink();
        }
        let apps: Map<String, Value> = notes.iter().map(|(a, l)| (a.clone(), Value::from(l.clone()))).collect();
        let mut doc = Map::new();
        doc.insert("version".into(), Value::from(1));
        doc.insert("apps".into(), Value::Object(apps));
        let text = serde_json::to_string_pretty(&Value::Object(doc)).expect("JSON");
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let mut prefix = self.path.file_name().unwrap_or_default().to_os_string();
        prefix.push(".");
        // A unique temp name in the same folder (0600): two writers never share one.
        let mut tmp = tempfile::Builder::new()
            .prefix(&prefix)
            .suffix(".tmp")
            .tempfile_in(dir)
            .map_err(|e| err(e.to_string()))?;
        tmp.write_all(text.as_bytes()).map_err(|e| err(e.to_string()))?;
        let tmp = tmp.into_temp_path();
        while_shared(|| std::fs::rename(&tmp, &self.path)).map_err(|e| err(e.to_string()))?;
        // Already moved: nothing is left to delete.
        let _ = tmp.keep();
        Ok(())
    }

    fn unlink(&self) -> Result<(), AppNotesError> {
        match while_shared(|| std::fs::remove_file(&self.path)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err(e.to_string())),
            _ => Ok(()),
        }
    }

    /// Append one note for `app`; returns the app's stored name (as first
    /// added, so "mail.app" adds to "Mail") and its notes.
    pub fn add(&self, app: &str, line: &str) -> Result<(String, Vec<String>), AppNotesError> {
        let (app, line) = (check_app(app)?, check_line(line)?);
        self.locked(|| {
            let mut notes = self.read()?;
            let key = app_key(&app);
            let i = match notes.iter().position(|(a, _)| app_key(a) == key) {
                Some(i) => i,
                None => {
                    if notes.len() >= MAX_APPS {
                        return Err(err(format!(
                            "notes are kept for at most {MAX_APPS} apps; remove one first"
                        )));
                    }
                    notes.push((app.clone(), Vec::new()));
                    notes.len() - 1
                }
            };
            let (stored, lines) = &mut notes[i];
            if lines.contains(&line) {
                // Exact text only (case counts). Two equal notes add nothing.
                return Err(err(format!("{stored} already has that note")));
            }
            if lines.len() >= MAX_LINES {
                return Err(err(format!(
                    "{stored} already has {MAX_LINES} notes; remove some first"
                )));
            }
            lines.push(line.clone());
            let out = notes[i].clone();
            self.write(&notes)?;
            Ok(out)
        })
    }

    /// Forget every note for `app`; returns its stored name, or None when it
    /// had none.
    pub fn remove(&self, app: &str) -> Result<Option<String>, AppNotesError> {
        let key = app_key(app);
        if key.is_empty() {
            return Ok(None);
        }
        self.locked(|| {
            let mut notes = self.read()?;
            let Some(i) = notes.iter().position(|(a, _)| app_key(a) == key) else {
                return Ok(None);
            };
            let (stored, _) = notes.remove(i);
            self.write(&notes)?;
            Ok(Some(stored))
        })
    }

    /// Delete the notes file (all apps).
    pub fn clear(&self) -> Result<(), AppNotesError> {
        self.locked(|| self.unlink())
    }
}
