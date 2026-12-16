//! Accessibility element tables from the client (`ax.elements`, `elements.py`).
//!
//! The client reads the target app's accessibility tree into a numbered table
//! (id, role, name, value, enabled, rect in the frame's pixels) and pushes it
//! when it changes. The planner gets it next to the screenshot and may act on
//! an element by id (`press #12`, `type #7 "Jev"`, `focus #3`) instead of
//! guessing pixels. The client re-reads the element before acting and refuses
//! with `stale_target` when it changed since the table.
//!
//! Privacy: tables are accepted only from a client that limits capture and
//! input to one target app. Elements whose centre is outside the frame are
//! dropped, so nothing the screenshot does not show reaches a model.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustfall_llm::CoordinateSpace;
use serde_json::{Map, Value, json};

use crate::commands::text::{char_printable, clen, quote, squash, take_chars};
use crate::commands::{Elements, element_name, element_role};
use crate::safety::unicode::is_cf;

/// What the prompt may carry; the client sends at most this many.
pub const MAX_ELEMENTS: usize = 150;
/// A table longer than this is refused outright.
pub const MAX_WIRE_ELEMENTS: usize = 300;
pub const MAX_TEXT: usize = 200;
pub const PROMPT_VALUE_CHARS: usize = 60;
/// help: the tooltip; ancestor: the nearest named ancestor of an element
/// without a name; dialog: the title and text of the dialog around it.
pub const TEXT_KEYS: &[&str] = &[
    "title",
    "label",
    "placeholder",
    "id",
    "value",
    "help",
    "ancestor",
    "dialog",
];

/// Roles a routine may press, focus or type into.
pub const ACTIONABLE: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXDisclosureTriangle",
    "AXTab",
    "AXTextField",
    "AXTextArea",
    "AXSearchField",
    "AXComboBox",
    "AXCell",
    "AXRow",
    "AXSlider",
    "AXIncrementor",
    "AXColorWell",
];

/// One line of printable text, capped at 200 characters; None when empty or
/// not a string. Format characters are dropped rather than spaced, so
/// "Se\u{200b}nd" reads as Send for the safety gate (`_clean_text`).
pub fn clean_text(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    let kept: String = s
        .chars()
        .filter(|&c| !is_cf(c))
        .map(|c| if char_printable(c) { c } else { ' ' })
        .collect();
    let s = take_chars(&squash(&kept), MAX_TEXT);
    (!s.is_empty()).then_some(s)
}

/// A JSON integer in the 32-bit range, as `_int`.
fn int32(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().filter(|v| (-(1i64 << 31)..(1i64 << 31)).contains(v)),
        _ => None,
    }
}

fn int_of(el: &Map<String, Value>, k: &str) -> i64 {
    el.get(k).and_then(Value::as_i64).unwrap_or(0)
}

/// Python's `round(a / b)` for the 0-1000 grid.
fn grid(v: i64, size: u32) -> i64 {
    (v as f64 * 1000.0 / f64::from(size.max(1))).round_ties_even() as i64
}

#[derive(Clone, Debug, PartialEq)]
pub struct ElementTable {
    /// The client's id for this table; element commands carry it back.
    pub table: String,
    pub frame_seq: u64,
    /// The frame size the rects are in.
    pub width: u32,
    pub height: u32,
    /// In the client's order (actionable and enabled first).
    pub elements: Vec<(i64, Map<String, Value>)>,
    pub truncated: bool,
}

impl Elements for ElementTable {
    fn get(&self, n: i64) -> Option<&Map<String, Value>> {
        self.elements.iter().find(|(k, _)| *k == n).map(|(_, e)| e)
    }

    fn table(&self) -> Value {
        json!(self.table)
    }
}

impl ElementTable {
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    pub fn fits(&self, width: u32, height: u32) -> bool {
        (self.width, self.height) == (width, height)
    }

    /// Compact prompt lines: `#2 button "Search" @734,144`. The point is the
    /// element's centre in the space the model writes, so it can match ids
    /// to the image.
    pub fn lines(&self, space: CoordinateSpace, limit: usize) -> Vec<String> {
        self.elements
            .iter()
            .take(limit)
            .map(|(n, el)| {
                let mut cx = int_of(el, "x") + int_of(el, "w").div_euclid(2);
                let mut cy = int_of(el, "y") + int_of(el, "h").div_euclid(2);
                if space == CoordinateSpace::Norm1000 {
                    (cx, cy) = (grid(cx, self.width), grid(cy, self.height));
                }
                let name = element_name(el);
                let mut line = format!("#{n} {}", element_role(el));
                if !name.is_empty() {
                    line += &format!(" {}", quote(&take_chars(&name, PROMPT_VALUE_CHARS)));
                }
                if let Some(value) = el.get("value").and_then(Value::as_str)
                    && !value.is_empty()
                    && value != name
                {
                    line += &format!(" = {}", quote(&take_chars(value, PROMPT_VALUE_CHARS)));
                }
                if el.get("enabled") == Some(&Value::Bool(false)) {
                    line += " (disabled)";
                }
                format!("{line} @{cx},{cy}")
            })
            .collect()
    }

    /// Names and values for a decision question ("App state ...").
    pub fn state_text(&self, limit: usize) -> String {
        let mut parts = vec![];
        for (_, el) in self.elements.iter().take(limit) {
            let name = element_name(el);
            let value = el.get("value").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() && value.is_empty() {
                continue;
            }
            let mut s = if name.is_empty() {
                element_role(el)
            } else {
                format!("{} {}", element_role(el), quote(&take_chars(&name, 40)))
            };
            if !value.is_empty() && value != name {
                s += &format!(" = {}", quote(&take_chars(value, PROMPT_VALUE_CHARS)));
            }
            parts.push(s);
        }
        parts.join("; ")
    }

    /// The smallest element under a point (ties: the lower id), with its id.
    pub fn hit(&self, x: i64, y: i64) -> Option<(i64, &Map<String, Value>)> {
        self.elements
            .iter()
            .filter(|(_, el)| {
                let (ex, ey, w, h) = (int_of(el, "x"), int_of(el, "y"), int_of(el, "w"), int_of(el, "h"));
                ex <= x && x < ex + w && ey <= y && y < ey + h
            })
            .min_by_key(|(n, el)| (int_of(el, "w") * int_of(el, "h"), *n))
            .map(|(n, el)| (*n, el))
    }
}

/// Validate an `ax.elements` payload. Keeps elements whose centre lies inside
/// the frame and caps the table at MAX_ELEMENTS in the client's order.
pub fn parse_table(data: &Map<String, Value>) -> Result<ElementTable, String> {
    let table = match data.get("table") {
        Some(Value::String(s)) if (1..=64).contains(&clen(s)) && s.chars().all(char_printable) => s.clone(),
        _ => return Err("invalid element table id".into()),
    };
    let seq = int32(data.get("frame_seq"))
        .filter(|s| *s >= 0)
        .ok_or("invalid element table frame_seq")?;
    let frame: Vec<i64> = match data.get("frame") {
        Some(Value::Array(a)) if a.len() == 2 => a.iter().filter_map(|v| int32(Some(v))).filter(|v| *v > 0).collect(),
        _ => vec![],
    };
    let [w, h] = frame[..] else {
        return Err("invalid element table frame size".into());
    };
    let els = match data.get("elements") {
        Some(Value::Array(a)) if a.len() <= MAX_WIRE_ELEMENTS => a,
        _ => return Err("invalid or oversized element list".into()),
    };
    let mut out: Vec<(i64, Map<String, Value>)> = vec![];
    for e in els {
        let e = e.as_object().ok_or("invalid element")?;
        let n = int32(e.get("n"));
        let role = clean_text(e.get("role"));
        let b = ["x", "y", "w", "h"].map(|k| int32(e.get(k)));
        let (Some(n), Some(role), [Some(x), Some(y), Some(ew), Some(eh)]) = (n, role, b) else {
            return Err("invalid element".into());
        };
        if n < 1 || out.iter().any(|(k, _)| *k == n) {
            return Err("invalid element".into());
        }
        let (cx, cy) = (x + ew.div_euclid(2), y + eh.div_euclid(2));
        if ew <= 0 || eh <= 0 || !(0 <= cx && cx < w && 0 <= cy && cy < h) {
            continue; // not on the frame: the model cannot see it, so it does not get it
        }
        let mut el = Map::new();
        el.insert("role".into(), json!(take_chars(&role, 64)));
        for (k, v) in [("x", x), ("y", y), ("w", ew), ("h", eh)] {
            el.insert(k.into(), json!(v));
        }
        for k in TEXT_KEYS {
            if let Some(v) = clean_text(e.get(*k)) {
                el.insert((*k).into(), json!(v));
            }
        }
        if e.get("enabled") == Some(&Value::Bool(false)) {
            el.insert("enabled".into(), json!(false));
        }
        out.push((n, el));
        if out.len() >= MAX_ELEMENTS {
            break;
        }
    }
    let capped = out.len() >= MAX_ELEMENTS && els.len() > out.len();
    Ok(ElementTable {
        table,
        frame_seq: seq as u64,
        width: w as u32,
        height: h as u32,
        elements: out,
        truncated: data.get("truncated") == Some(&Value::Bool(true)) || capped,
    })
}

#[derive(Default)]
struct Store {
    latest: Option<Arc<ElementTable>>,
    received: u64,
}

/// The newest table from the client, and a way to wait for one that matches
/// a frame (the client reads accessibility right after it sends the frame).
#[derive(Default)]
pub struct ElementStore {
    s: Mutex<Store>,
}

impl ElementStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, Store> {
        self.s.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn put(&self, table: ElementTable) {
        let mut s = self.lock();
        s.latest = Some(Arc::new(table));
        s.received += 1;
    }

    pub fn latest(&self) -> Option<Arc<ElementTable>> {
        self.lock().latest.clone()
    }

    /// An `ax.elements` payload: a full table, or `unchanged: true` saying the
    /// table it names still holds for a newer frame.
    pub fn receive(&self, data: &Map<String, Value>) -> Result<(), String> {
        if data.get("unchanged") == Some(&Value::Bool(true)) {
            let mut s = self.lock();
            let Some(t) = s.latest.clone() else { return Ok(()) };
            let seq = int32(data.get("frame_seq"));
            let same_frame = data.get("frame") == Some(&json!([t.width, t.height]));
            if let Some(seq) = seq
                && data.get("table") == Some(&json!(t.table))
                && same_frame
            {
                let mut t = ElementTable::clone(&t);
                t.frame_seq = t.frame_seq.max(seq.max(0) as u64);
                s.latest = Some(Arc::new(t));
                s.received += 1;
            }
            return Ok(());
        }
        self.put(parse_table(data)?);
        Ok(())
    }

    pub fn clear(&self) {
        self.lock().latest = None;
    }

    pub fn for_frame(&self, width: u32, height: u32) -> Option<Arc<ElementTable>> {
        self.lock().latest.clone().filter(|t| t.fits(width, height))
    }

    /// The newest table for this frame size, waiting (bounded) for one read
    /// at or after frame `seq` when the newest is older.
    pub async fn wait_for(&self, seq: u64, width: u32, height: u32, timeout: Duration) -> Option<Arc<ElementTable>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            {
                let s = self.lock();
                let fresh = s.latest.as_ref().is_some_and(|t| t.frame_seq >= seq);
                if fresh || s.received == 0 || tokio::time::Instant::now() >= deadline {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.for_frame(width, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(v: Value) -> Result<ElementTable, String> {
        parse_table(v.as_object().unwrap())
    }

    #[test]
    fn drops_what_the_frame_does_not_show_and_cleans_text() {
        let t = table(json!({"table": "t1", "frame_seq": 3, "frame": [100, 50], "elements": [
            {"n": 2, "role": "AXButton", "x": 10, "y": 10, "w": 20, "h": 10, "title": "Se\u{200b}nd", "enabled": false},
            {"n": 3, "role": "AXButton", "x": 95, "y": 10, "w": 20, "h": 10, "title": "off frame"},
            {"n": 4, "role": "AXTextField", "x": 0, "y": 30, "w": 100, "h": 20, "value": "hi"},
        ]}))
        .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(
            t.lines(CoordinateSpace::Pixels, MAX_ELEMENTS),
            ["#2 button \"Send\" (disabled) @20,15", "#4 textfield = \"hi\" @50,40"]
        );
        assert_eq!(
            t.lines(CoordinateSpace::Norm1000, 1),
            ["#2 button \"Send\" (disabled) @200,300"]
        );
        assert_eq!(t.hit(15, 12).map(|(n, _)| n), Some(2));
        assert_eq!(t.hit(50, 45).map(|(n, _)| n), Some(4));
        assert_eq!(t.hit(99, 1), None);
        assert_eq!(t.table(), json!("t1"));
    }

    #[test]
    fn refuses_malformed_tables() {
        for bad in [
            json!({"table": "", "frame_seq": 1, "frame": [10, 10], "elements": []}),
            json!({"table": "t", "frame_seq": -1, "frame": [10, 10], "elements": []}),
            json!({"table": "t", "frame_seq": 1, "frame": [10, 0], "elements": []}),
            json!({"table": "t", "frame_seq": 1, "frame": [10, 10], "elements": [{"n": 0, "role": "x", "x": 0, "y": 0, "w": 1, "h": 1}]}),
            json!({"table": "t", "frame_seq": 1, "frame": [10, 10], "elements": [{"n": 1, "role": "x", "x": 0, "y": 0, "w": 2, "h": 2}, {"n": 1, "role": "x", "x": 0, "y": 0, "w": 2, "h": 2}]}),
        ] {
            assert!(table(bad.clone()).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn unchanged_tables_advance_their_frame() {
        let store = ElementStore::default();
        assert!(store.wait_for(5, 10, 10, Duration::from_millis(50)).await.is_none());
        let data = json!({"table": "t", "frame_seq": 1, "frame": [10, 10], "elements": []});
        store.receive(data.as_object().unwrap()).unwrap();
        let same = json!({"unchanged": true, "table": "t", "frame_seq": 5, "frame": [10, 10]});
        store.receive(same.as_object().unwrap()).unwrap();
        let t = store.wait_for(5, 10, 10, Duration::from_millis(50)).await.unwrap();
        assert_eq!(t.frame_seq, 5);
        assert!(store.for_frame(20, 10).is_none());
    }
}
