//! Session-only routine lookup (`server/routines.py`). The client owns its
//! local files and sends its catalog with `routines.set`; replay is
//! `Brain::replay`.

use std::collections::HashMap;

use rustfall_brain::commands::text::{clen, printable};
use rustfall_brain::routines::Routine;
use rustfall_brain::safety::unicode::casefold;
use serde_json::{Map, Value};

pub const MAX_ROUTINES: usize = 32;

/// Python's `" ".join(name.split()).casefold()`.
fn key(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        .filter(|w| !w.is_empty())
        .collect();
    casefold(&words.join(" "))
}

/// The client's named routines, by lookup key.
pub fn catalog(data: &Map<String, Value>, secrets: &[String]) -> Result<HashMap<String, Routine>, String> {
    let rows = data
        .get("routines")
        .and_then(Value::as_array)
        .filter(|r| r.len() <= MAX_ROUTINES)
        .ok_or("invalid routine list")?;
    let mut out = HashMap::new();
    for row in rows {
        let r = row
            .as_object()
            .filter(|r| r.len() == 2 && r.contains_key("name") && r.contains_key("plan"));
        let r = r.ok_or("invalid named routine")?;
        let name = r["name"]
            .as_str()
            .filter(|n| clen(n) <= 80 && printable(n) && !key(n).is_empty());
        let name = name.ok_or("invalid routine name")?;
        let k = key(name);
        if out.contains_key(&k) {
            return Err("duplicate routine name".into());
        }
        out.insert(k, Routine::read(&r["plan"], secrets)?);
    }
    Ok(out)
}

/// The routine `run <name>` asks for. Speech transcription often adds a
/// final period: the exact name wins, then the name without it.
pub fn find<'a>(routines: &'a HashMap<String, Routine>, text: &str, exact: bool) -> Option<&'a Routine> {
    let k = key(text);
    let (verb, name) = k.split_once(' ').unwrap_or((&k, ""));
    if verb != "run" {
        return None;
    }
    if exact || routines.contains_key(name) {
        return routines.get(name);
    }
    routines.get(name.strip_suffix('.').unwrap_or(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan() -> Value {
        json!({"request": "search Jev", "target": "Mail",
               "steps": [{"action": "press", "role": "AXButton", "label": "Compose"}]})
    }

    #[test]
    fn names_match_loosely_but_never_twice() {
        let d = json!({"routines": [{"name": "Morning  Mail", "plan": plan()}]});
        let c = catalog(d.as_object().unwrap(), &[]).unwrap();
        assert!(find(&c, "run morning mail.", false).is_some());
        assert!(find(&c, "Run  MORNING mail", true).is_some());
        assert!(find(&c, "run morning mail.", true).is_none());
        assert!(find(&c, "start morning mail", false).is_none());
        let dup = json!({"routines": [{"name": "a", "plan": plan()}, {"name": "A", "plan": plan()}]});
        assert_eq!(
            catalog(dup.as_object().unwrap(), &[]).unwrap_err(),
            "duplicate routine name"
        );
        let bad = json!({"routines": [{"name": "a", "plan": plan(), "x": 1}]});
        assert_eq!(
            catalog(bad.as_object().unwrap(), &[]).unwrap_err(),
            "invalid named routine"
        );
    }
}
