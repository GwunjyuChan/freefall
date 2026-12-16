//! Portable steps from an acknowledged task (`tasks/routines.py`). Never
//! serialize a raw command or an accessibility value.
//!
//! A routine is the element actions of a task that finished: press, focus and
//! type into a search field, each named by role and label, never by
//! coordinates. Replaying it resolves each step against the live element
//! table; anything it cannot resolve exactly hands over to the planner.

use rustfall_llm::redact::redact;
use serde_json::{Map, Value, json};

use crate::commands::keys::KeyHost;
use crate::commands::text::{clen, printable, py_strip, quote};
use crate::commands::{Bounds, Command, Parsed, MUTATING, command_element, element_dialog, element_name, parse_line};
use crate::decide::local::readings;
use crate::elements::{ACTIONABLE, ElementTable};
use crate::safety::gate::{SENSITIVE_FIELD, SafetyGate, fast_name_ok};
use crate::safety::unicode::{casefold, is_alpha};

pub const MAX_STEPS: usize = 40;

/// A non-empty printable line of at most `limit` characters with nothing to redact.
fn public_line(value: Option<&str>, limit: usize, secrets: &[String]) -> bool {
    let Some(v) = value else { return false };
    (1..=limit).contains(&clen(v)) && !py_strip(v).is_empty() && printable(v) && redact(v, secrets) == v
}

/// Unknown focus, a dialog, or a credential-like alias rules out recording
/// the whole task. Checked again against the live field.
fn search_field(el: &Map<String, Value>) -> bool {
    SafetyGate::fast_field(Some(el))
        && (el.get("role").and_then(Value::as_str) == Some("AXSearchField")
            || casefold(&element_name(el)).contains("search"))
}

/// Python's `str.split()`.
fn words(s: &str) -> Vec<&str> {
    s.split(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        .filter(|w| !w.is_empty())
        .collect()
}

/// The `index`-th word (from 1) of the request, when it is a plain search term.
fn word(request: &str, index: Option<i64>) -> Result<String, String> {
    let ws = words(request);
    let i = index
        .filter(|i| (1..=ws.len() as i64).contains(i))
        .ok_or("invalid routine word")?;
    let w = ws[i as usize - 1];
    if clen(w) > 40 || !w.chars().all(is_alpha) || !fast_name_ok(w) {
        return Err("not a plain search term".into());
    }
    Ok(w.to_string())
}

fn valid_goal(request: &str, target: &str, secrets: &[String]) -> bool {
    public_line(Some(request), 512, secrets)
        && public_line(Some(target), 256, secrets)
        && !readings(request).iter().any(|r| SENSITIVE_FIELD.search(r))
}

fn actionable(role: &str) -> bool {
    ACTIONABLE.contains(&role)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// press | focus | type | plan
    pub action: String,
    pub role: String,
    pub label: String,
    pub word: Option<i64>,
}

impl Step {
    fn plan() -> Self {
        Self {
            action: "plan".into(),
            role: String::new(),
            label: String::new(),
            word: None,
        }
    }

    pub fn payload(&self) -> Value {
        if self.action == "plan" && self.role.is_empty() {
            return json!({"action": "plan"});
        }
        let mut m = Map::new();
        m.insert("action".into(), json!(self.action));
        m.insert("role".into(), json!(self.role));
        m.insert("label".into(), json!(self.label));
        if let Some(w) = self.word {
            m.insert("word".into(), json!(w));
        }
        Value::Object(m)
    }

    pub fn read(data: &Value, request: &str, secrets: &[String]) -> Result<Self, String> {
        if *data == json!({"action": "plan"}) {
            return Ok(Self::plan());
        }
        let d = data.as_object().ok_or("invalid routine step")?;
        let action = d.get("action").and_then(Value::as_str).unwrap_or("");
        let role = d.get("role").and_then(Value::as_str);
        let (true, Some(role)) = (matches!(action, "press" | "focus" | "type" | "plan"), role) else {
            return Err("invalid routine action or role".into());
        };
        if !actionable(role) {
            return Err("invalid routine action or role".into());
        }
        let label = d.get("label").and_then(Value::as_str);
        if !public_line(label, 200, secrets) {
            return Err("invalid routine label".into());
        }
        // Only an integer word means anything; any other value fails the
        // word check (type) or is unexpected (press, focus).
        let w = d.get("word").and_then(|v| v.as_i64().filter(|_| v.is_i64() || v.is_u64()));
        let step = Self {
            action: action.into(),
            role: role.into(),
            label: label.unwrap_or("").into(),
            word: w,
        };
        if action == "type" {
            let mut el = Map::new();
            el.insert("role".into(), json!(role));
            el.insert("title".into(), json!(step.label));
            if !search_field(&el) {
                return Err("not a search field".into());
            }
            word(request, step.word)?;
        } else if d.contains_key("word") {
            return Err("unexpected routine word".into());
        }
        if *data != step.payload() {
            return Err("unexpected routine field".into());
        }
        Ok(step)
    }

    /// An element command for exactly one enabled target in this table.
    pub fn resolve(&self, table: &ElementTable, request: &str, host: KeyHost) -> Option<Command> {
        if self.action == "plan" || table.truncated {
            return None;
        }
        let matches: Vec<&(i64, Map<String, Value>)> = table
            .elements
            .iter()
            .filter(|(_, el)| {
                el.get("role").and_then(Value::as_str) == Some(self.role.as_str()) && element_name(el) == self.label
            })
            .collect();
        let [(n, el)] = matches[..] else { return None };
        if el.get("enabled") == Some(&Value::Bool(false)) || !element_dialog(el).is_empty() {
            return None;
        }
        let mut line = format!("{} #{n}", self.action);
        if self.action == "type" {
            if !search_field(el) {
                return None;
            }
            line += &format!(" {}", quote(&word(request, self.word).ok()?));
        }
        let bounds = Bounds {
            width: Some(i64::from(table.width)),
            height: Some(i64::from(table.height)),
        };
        match parse_line(&line, bounds, 0, Some(table), host)? {
            Parsed::Command(c) => Some(c),
            Parsed::Rejected(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routine {
    pub request: String,
    pub target: String,
    pub steps: Vec<Step>,
}

impl Routine {
    pub fn payload(&self) -> Value {
        json!({"request": self.request, "target": self.target,
               "steps": self.steps.iter().map(Step::payload).collect::<Vec<_>>()})
    }

    pub fn read(data: &Value, secrets: &[String]) -> Result<Self, String> {
        let d = data.as_object().ok_or("invalid routine")?;
        let mut keys: Vec<&str> = d.keys().map(String::as_str).collect();
        keys.sort_unstable();
        if keys != ["request", "steps", "target"] {
            return Err("invalid routine".into());
        }
        let (Some(request), Some(target), Some(steps)) = (
            d["request"].as_str(),
            d["target"].as_str(),
            d["steps"].as_array(),
        ) else {
            return Err("invalid routine".into());
        };
        if !valid_goal(request, target, secrets) || !(1..=MAX_STEPS).contains(&steps.len()) {
            return Err("invalid routine".into());
        }
        let steps = steps
            .iter()
            .map(|s| Step::read(s, request, secrets))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            request: request.into(),
            target: target.into(),
            steps,
        })
    }
}

/// The steps of a task as it runs, until it ends or does something a
/// routine must not repeat.
#[derive(Clone, Debug)]
pub struct Recording {
    pub request: String,
    pub target: String,
    pub steps: Vec<Step>,
    pub eligible: bool,
}

impl Recording {
    pub fn new(request: &str, target: &str) -> Self {
        Self {
            request: request.into(),
            target: target.into(),
            steps: vec![],
            eligible: true,
        }
    }

    /// A line the client acknowledged. `hit`: the element under a pixel click.
    pub fn acknowledge(&mut self, cmd: &Command, hit: Option<&Map<String, Value>>) {
        if !self.eligible || !MUTATING.contains(&cmd.verb.as_str()) {
            return;
        }
        if self.steps.len() >= MAX_STEPS || cmd.verb == "type" || cmd.args.contains_key("dictation_id") {
            self.eligible = false; // never save a partial task or typing into unknown focus
            return;
        }
        let mut el = command_element(cmd);
        let mut action = match el {
            Some(_) => cmd.verb.strip_prefix("el_").unwrap_or(&cmd.verb).to_string(),
            None => "plan".to_string(),
        };
        if hit.is_some() {
            el = hit;
        }
        let left_single = cmd.args.get("button").and_then(Value::as_str) == Some("left")
            && cmd.args.get("count").and_then(Value::as_i64) == Some(1);
        if cmd.verb == "click" && left_single {
            el = hit;
            action = "press".into();
        }
        let mut w = None;
        if cmd.verb == "el_type" {
            // Refer to a word the user supplied. Never copy the model's typed text.
            let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or("");
            let index = words(&self.request).iter().position(|x| *x == text);
            let ok = el.is_some_and(search_field)
                && index.is_some_and(|i| word(&self.request, Some(i as i64 + 1)).is_ok());
            if !ok {
                self.eligible = false;
                return;
            }
            w = index.map(|i| i as i64 + 1);
        }
        match el {
            Some(el)
                if el.get("role").and_then(Value::as_str).is_some_and(actionable)
                    && !element_name(el).is_empty()
                    && element_dialog(el).is_empty() =>
            {
                self.steps.push(Step {
                    action,
                    role: el.get("role").and_then(Value::as_str).unwrap_or("").into(),
                    label: element_name(el),
                    word: w,
                });
            }
            // Never reuse bare coordinates or key sequences.
            _ => self.steps.push(Step::plan()),
        }
    }

    pub fn candidate(&self, status: &str, secrets: &[String]) -> Option<Routine> {
        if status != "done" || !self.eligible || self.steps.is_empty() {
            return None;
        }
        if !valid_goal(&self.request, &self.target, secrets) {
            return None;
        }
        let labels_ok = self
            .steps
            .iter()
            .filter(|s| !s.role.is_empty())
            .all(|s| public_line(Some(&s.label), 200, secrets));
        labels_ok.then(|| Routine {
            request: self.request.clone(),
            target: self.target.clone(),
            steps: self.steps.clone(),
        })
    }
}
