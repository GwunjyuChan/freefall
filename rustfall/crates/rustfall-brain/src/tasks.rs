//! Task store (SQLite): active / queued / done tasks, notes and history.
//!
//! Port of `src/freefall/tasks/__init__.py`. The schema is the same, so the
//! Python brain and Rustfall can open each other's `tasks.sqlite`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot create the task folder: {0}")]
    Io(#[from] std::io::Error),
}

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('active','queued','done')),
  created REAL NOT NULL,
  updated REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER,
  text TEXT NOT NULL,
  created REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS history (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER,
  session TEXT,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  created REAL NOT NULL
);
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub status: String,
}

pub struct TaskStore {
    db: Connection,
    pub session: String,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        title: r.get(1)?,
        status: r.get(2)?,
    })
}

/// Python's `Path.mkdir(mode=0o700, parents=True, exist_ok=True)`: parents get
/// the default mode, the folder itself is private. An existing folder is left as is.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        other => other,
    }
}

impl TaskStore {
    /// `":memory:"` keeps the store in memory, as in Python.
    pub fn open(path: impl AsRef<Path>, session: &str) -> Result<Self, Error> {
        let path = path.as_ref();
        let db = if path.as_os_str() == ":memory:" {
            Connection::open_in_memory()?
        } else {
            // Private like the brain's control socket, which shares this folder.
            if let Some(parent) = path.parent() {
                private_dir(parent)?;
            }
            Connection::open(path)?
        };
        db.execute_batch(SCHEMA)?;
        Ok(Self {
            db,
            session: session.to_string(),
        })
    }

    pub fn in_memory(session: &str) -> Result<Self, Error> {
        Self::open(":memory:", session)
    }

    pub fn add(&self, title: &str, activate: bool) -> Result<Task, Error> {
        let now = now();
        let mut status = "queued";
        if activate || self.active()?.is_none() {
            self.deactivate()?;
            status = "active";
        }
        self.db.execute(
            "INSERT INTO tasks (title, status, created, updated) VALUES (?,?,?,?)",
            params![title, status, now, now],
        )?;
        let id = self.db.last_insert_rowid();
        self.log("task_add", title, Some(id))?;
        Ok(Task {
            id,
            title: title.to_string(),
            status: status.to_string(),
        })
    }

    fn deactivate(&self) -> Result<(), Error> {
        self.db.execute(
            "UPDATE tasks SET status='queued', updated=? WHERE status='active'",
            params![now()],
        )?;
        Ok(())
    }

    pub fn activate(&self, task_id: i64) -> Result<Option<Task>, Error> {
        if self.get(task_id)?.is_none() {
            return Ok(None);
        }
        self.deactivate()?;
        self.db.execute(
            "UPDATE tasks SET status='active', updated=? WHERE id=?",
            params![now(), task_id],
        )?;
        self.log("task_activate", "", Some(task_id))?;
        self.get(task_id)
    }

    pub fn done(&self, task_id: i64) -> Result<Option<Task>, Error> {
        if self.get(task_id)?.is_none() {
            return Ok(None);
        }
        self.db.execute(
            "UPDATE tasks SET status='done', updated=? WHERE id=?",
            params![now(), task_id],
        )?;
        self.log("task_done", "", Some(task_id))?;
        self.get(task_id)
    }

    pub fn get(&self, task_id: i64) -> Result<Option<Task>, Error> {
        Ok(self
            .db
            .query_row("SELECT id, title, status FROM tasks WHERE id=?", params![task_id], row)
            .optional()?)
    }

    pub fn active(&self) -> Result<Option<Task>, Error> {
        Ok(self
            .db
            .query_row(
                "SELECT id, title, status FROM tasks WHERE status='active' ORDER BY updated DESC",
                [],
                row,
            )
            .optional()?)
    }

    pub fn list(&self, status: Option<&str>) -> Result<Vec<Task>, Error> {
        match status.filter(|s| !s.is_empty()) {
            Some(s) => {
                let mut stmt = self
                    .db
                    .prepare("SELECT id, title, status FROM tasks WHERE status=? ORDER BY id")?;
                Ok(stmt.query_map(params![s], row)?.collect::<Result<_, _>>()?)
            }
            None => {
                let mut stmt = self.db.prepare("SELECT id, title, status FROM tasks ORDER BY id")?;
                Ok(stmt.query_map([], row)?.collect::<Result<_, _>>()?)
            }
        }
    }

    /// Note on the given task, or on the active one when none is given.
    pub fn note(&self, text: &str, task_id: Option<i64>) -> Result<(), Error> {
        let task_id = match task_id {
            Some(id) => Some(id),
            None => self.active()?.map(|t| t.id),
        };
        self.note_for(task_id, text)
    }

    /// Save to the chosen task. An unassigned note stays unassigned.
    pub fn note_for(&self, task_id: Option<i64>, text: &str) -> Result<(), Error> {
        self.db.execute(
            "INSERT INTO notes (task_id, text, created) VALUES (?,?,?)",
            params![task_id, text, now()],
        )?;
        Ok(())
    }

    /// The newest `limit` notes, oldest first.
    pub fn notes(&self, task_id: Option<i64>, limit: i64) -> Result<Vec<String>, Error> {
        let mut out: Vec<String> = match task_id {
            None => {
                let mut stmt = self.db.prepare("SELECT text FROM notes ORDER BY id DESC LIMIT ?")?;
                stmt.query_map(params![limit], |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            }
            Some(id) => {
                let mut stmt = self
                    .db
                    .prepare("SELECT text FROM notes WHERE task_id=? ORDER BY id DESC LIMIT ?")?;
                stmt.query_map(params![id, limit], |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            }
        };
        out.reverse();
        Ok(out)
    }

    pub fn log(&self, kind: &str, text: &str, task_id: Option<i64>) -> Result<(), Error> {
        self.db.execute(
            "INSERT INTO history (task_id, session, kind, text, created) VALUES (?,?,?,?,?)",
            params![task_id, self.session, kind, text, now()],
        )?;
        Ok(())
    }

    /// Open tasks, one per line, or `none`.
    pub fn summary(&self) -> Result<String, Error> {
        let lines: Vec<String> = self
            .list(None)?
            .into_iter()
            .filter(|t| t.status != "done")
            .map(|t| format!("#{} [{}] {}", t.id, t.status, t.title))
            .collect();
        Ok(if lines.is_empty() {
            "none".to_string()
        } else {
            lines.join("\n")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_task_is_active_and_later_ones_queue() {
        let s = TaskStore::in_memory("s1").unwrap();
        assert_eq!(s.summary().unwrap(), "none");
        let a = s.add("write report", false).unwrap();
        assert_eq!(a.status, "active");
        let b = s.add("book flight", false).unwrap();
        assert_eq!(b.status, "queued");
        let c = s.add("urgent", true).unwrap();
        assert_eq!(c.status, "active");
        assert_eq!(s.get(a.id).unwrap().unwrap().status, "queued");
        assert_eq!(s.active().unwrap().unwrap().id, c.id);
        s.done(c.id).unwrap();
        assert!(s.active().unwrap().is_none());
        assert_eq!(
            s.summary().unwrap(),
            "#1 [queued] write report\n#2 [queued] book flight"
        );
        assert_eq!(s.activate(b.id).unwrap().unwrap().status, "active");
        assert!(s.activate(99).unwrap().is_none());
        assert!(s.done(99).unwrap().is_none());
        assert_eq!(s.list(Some("done")).unwrap().len(), 1);
        assert_eq!(s.list(None).unwrap().len(), 3);
    }

    #[test]
    fn notes_go_to_the_active_task_and_come_back_in_order() {
        let s = TaskStore::in_memory("").unwrap();
        s.note("loose", None).unwrap();
        let t = s.add("t", false).unwrap();
        for i in 0..12 {
            s.note(&format!("n{i}"), None).unwrap();
        }
        let notes = s.notes(Some(t.id), 10).unwrap();
        assert_eq!(notes.first().unwrap(), "n2");
        assert_eq!(notes.last().unwrap(), "n11");
        assert_eq!(s.notes(None, 20).unwrap()[0], "loose");
        s.note_for(None, "unassigned").unwrap();
        assert_eq!(s.notes(Some(t.id), 1).unwrap(), vec!["n11"]);
    }

    #[test]
    fn opens_a_file_in_a_new_private_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data").join("tasks.sqlite");
        {
            let s = TaskStore::open(&path, "a").unwrap();
            s.add("persisted", false).unwrap();
        }
        let s = TaskStore::open(&path, "b").unwrap();
        assert_eq!(s.active().unwrap().unwrap().title, "persisted");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn schema_matches_python() {
        let py = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../src/freefall/tasks/__init__.py");
        // A Windows checkout may have CRLF line endings.
        let src = std::fs::read_to_string(py).unwrap().replace("\r\n", "\n");
        let start = src.find("SCHEMA = \"\"\"").unwrap() + "SCHEMA = \"\"\"".len();
        let end = start + src[start..].find("\"\"\"").unwrap();
        assert_eq!(&src[start..end], SCHEMA);
    }
}
