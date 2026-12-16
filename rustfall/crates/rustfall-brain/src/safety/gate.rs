//! Safety gate: allow / confirm / deny every command before it runs
//! (src/freefall/safety/gate.py; its docstring has the full rules).
//!
//! 1. Hard deny rules (dangerous shell text).
//! 2. Always-confirm rules (deleting and sending key combos, typed text with
//!    a line break).
//! 3. The decider's risk score for mutating commands, with a timeout; the
//!    offline heuristic answers if the decider is slow or fails.
//! 4. The floor: a target whose own name is a risky word asks even on a low
//!    score.
//!
//! A fast path skips the decider for `press #N` on, and one plain line typed
//! into, an ordinary named text field.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use rustfall_llm::Frame;
use rustfall_llm::pyre::PyRegex;
use serde_json::{Map, Value};

use super::rules;
use super::unicode::{is_alpha, is_cc, is_cf, is_nd, letter_script};
use crate::commands::text::{py_repr, take_chars};
use crate::commands::{
    Command, command_element, element_describe, element_dialog, element_name, element_names, quote_text as quote,
};
use crate::decide::local::{BACKS_OUT, answer as local_answer, normalize, readings, risky};
use crate::decide::{Answer, DecideError, Decider};
use crate::prompt::Platform;

static DENY_TEXT: LazyLock<PyRegex> = LazyLock::new(|| rules::DENY_TEXT.compile());
static WINDOWS_DENY_TEXT: LazyLock<PyRegex> = LazyLock::new(|| rules::WINDOWS_DENY_TEXT.compile());
pub(crate) static SENSITIVE_FIELD: LazyLock<PyRegex> = LazyLock::new(|| rules::SENSITIVE_FIELD.compile());

static IFS: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(r"\$\{IFS\}|\$IFS", rustfall_llm::pyre::NONE));
static CONTINUED: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(r"\\\r?\n", rustfall_llm::pyre::NONE));
static ANSI_QUOTED: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(r"\$'([\w./-]*)'", rustfall_llm::pyre::NONE));
static QUOTED_WORD: LazyLock<PyRegex> =
    LazyLock::new(|| PyRegex::new(r#"(['"])([\w./-]*)\1"#, rustfall_llm::pyre::NONE));
static ESCAPED: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(r"\\(?=[A-Za-z0-9])", rustfall_llm::pyre::NONE));

/// Undo shell obfuscation for the deny check only; the typed text is unchanged.
pub fn normalize_for_deny(text: &str) -> String {
    let out = IFS.sub(text, " ");
    let out = CONTINUED.sub(&out, " ");
    let out = ANSI_QUOTED.sub(&out, "${1}");
    let out = QUOTED_WORD.sub(&out, "${2}");
    ESCAPED.sub(&out, "").into_owned()
}

pub fn deny_text(text: &str) -> bool {
    DENY_TEXT.search(&normalize_for_deny(text))
}

pub fn windows_deny_text(text: &str) -> bool {
    WINDOWS_DENY_TEXT.search(text)
}

type Combo = &'static [&'static str];

/// Move to Trash, Empty Trash, delete immediately.
const CONFIRM_COMBOS: &[Combo] = &[
    &["cmd", "delete"],
    &["cmd", "shift", "delete"],
    &["cmd", "option", "delete"],
];
/// Windows: Shift+Delete deletes without the Recycle Bin.
const WINDOWS_CONFIRM_COMBOS: &[Combo] = &[&["shift", "forwarddelete"]];
const SEND_COMBOS: &[Combo] = &[&["cmd", "return"], &["cmd", "shift", "d"]];
const WINDOWS_SEND_COMBOS: &[Combo] = &[&["control", "return"], &["option", "s"]];
pub const FOCUS_KEYS: &[&str] = &["return", "space"];
const SAFE_KEYS: &[&str] = &[
    "up", "down", "left", "right", "tab", "escape", "pageup", "pagedown", "home", "end",
];
pub const MODIFIER_KEYS: &[&str] = &["cmd", "control", "option", "shift", "fn"];
const CHORD_MODIFIERS: &[&str] = &["cmd", "control", "option"];
const SAFE_COMBOS: &[Combo] = &[
    &["cmd", "l"],
    &["cmd", "t"],
    &["cmd", "f"],
    &["cmd", "c"],
    &["cmd", "a"],
    &["cmd", "z"],
    &["cmd", "space"],
    &["cmd", "tab"],
    &["cmd", "shift", "t"],
    &["cmd", "r"],
    &["cmd", "["],
    &["cmd", "]"],
    &["cmd", "="],
    &["cmd", "+"],
    &["cmd", "-"],
    &["shift", "tab"],
    &["cmd", "shift", "tab"],
    &["control", "tab"],
    &["control", "shift", "tab"],
];
const WINDOWS_SAFE_COMBOS: &[Combo] = &[
    &["control", "l"],
    &["control", "t"],
    &["control", "f"],
    &["control", "c"],
    &["control", "a"],
    &["control", "z"],
    &["control", "r"],
    &["control", "tab"],
    &["control", "="],
    &["control", "+"],
    &["control", "-"],
    &["shift", "tab"],
    &["option", "tab"],
    &["control", "shift", "tab"],
    &["control", "shift", "t"],
];
const CHECK_VERBS: &[&str] = &[
    "click", "double", "drag", "type", "press", "el_press", "el_type", "open",
];
const TEXT_VERBS: &[&str] = &["type", "el_type"];
const FAST_INPUT_ROLES: &[&str] = &["AXTextField", "AXSearchField"];
const FAST_VERBS: &[&str] = &["el_press", "el_type"];
/// The client's error when a fast line's field refuses AX focus.
pub const AX_FOCUS_FAILED: &str = "ax_focus_failed";

/// Characters that type as Return.
pub fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{3}' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

pub fn has_line_break(text: &str) -> bool {
    text.chars().any(is_line_break)
}

pub type Keys = BTreeSet<String>;

fn set(keys: &[&str]) -> Keys {
    keys.iter().map(|k| k.to_string()).collect()
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => true,
    }
}

/// `press` or `hold` of Space or Return: it presses whatever has focus.
pub fn is_focus_key(cmd: &Command) -> bool {
    if cmd.verb == "press" {
        return str_list(cmd.args.get("keys"))
            .iter()
            .any(|k| FOCUS_KEYS.contains(&k.as_str()));
    }
    cmd.verb == "hold" && FOCUS_KEYS.contains(&cmd.str("key"))
}

/// Space or Return reaching whatever has focus.
pub fn presses_focus(cmd: &Command) -> bool {
    if is_focus_key(cmd) {
        return true;
    }
    let text = cmd.str("text");
    TEXT_VERBS.contains(&cmd.verb.as_str()) && (text.contains(' ') || has_line_break(text))
}

/// Where typed text can first move focus out of the field (in characters), or None.
pub fn leaves_field_at(text: &str) -> Option<usize> {
    text.chars().position(|c| !is_line_break(c) && is_cc(c))
}

fn tab_then_press(text: &str) -> bool {
    match leaves_field_at(text) {
        Some(i) => {
            let rest: String = text.chars().skip(i).collect();
            rest.contains(' ') || has_line_break(&rest)
        }
        None => false,
    }
}

/// rightcmd -> cmd.
fn unside(k: &str) -> String {
    match k.strip_prefix("right") {
        Some(rest) if k != "right" => rest.to_string(),
        _ => k.to_string(),
    }
}

/// The key a typed character goes down as.
fn typed_key(c: char) -> String {
    if is_line_break(c) {
        return "return".into();
    }
    match c {
        ' ' => "space".into(),
        '\t' => "tab".into(),
        c => c.to_lowercase().collect(),
    }
}

const KNOWN_SCRIPTS: &[&str] = &[
    "LATIN",
    "CYRILLIC",
    "ARABIC",
    "DEVANAGARI",
    "CJK",
    "HIRAGANA",
    "KATAKANA",
    "HANGUL",
];

/// True only for a field name the fast path understands and that names
/// nothing sensitive. Fails closed.
pub fn fast_name_ok(text: &str) -> bool {
    let n = normalize(text);
    let letters: Vec<char> = n.chars().filter(|c| is_alpha(*c)).collect();
    if letters.len() < 2 || n.chars().any(is_nd) {
        return false;
    }
    let mut scripts = BTreeSet::new();
    for c in letters {
        match letter_script(c).filter(|s| KNOWN_SCRIPTS.contains(s)) {
            Some(s) => {
                scripts.insert(s);
            }
            None => return false,
        }
    }
    if scripts.contains("LATIN") && scripts.contains("CYRILLIC") {
        return false;
    }
    if risky(text) {
        return false;
    }
    !readings(text).iter().any(|r| SENSITIVE_FIELD.search(r))
}

/// One line of plain text: no line break, control or format character.
pub fn plain_line(text: &str) -> bool {
    !has_line_break(text) && !text.chars().any(|c| is_cc(c) || is_cf(c))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Allow,
    Confirm,
    Deny,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Allow => "allow",
            Action::Confirm => "confirm",
            Action::Deny => "deny",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub action: Action,
    pub reason: String,
    /// Normalized 0..1.
    pub risk: Option<f64>,
    pub decision_ms: Option<f64>,
    pub backend: String,
    /// Allowed by the fast path, without a decider call.
    pub fast: bool,
}

impl Verdict {
    pub fn new(action: Action, reason: impl Into<String>) -> Self {
        Self {
            action,
            reason: reason.into(),
            risk: None,
            decision_ms: None,
            backend: String::new(),
            fast: false,
        }
    }

    pub fn allow() -> Self {
        Self::new(Action::Allow, "")
    }
}

/// The answer's score on 0..1, or None when it is unusable: missing, a
/// boolean, a string, not finite or outside 0..levels-1. Never clamped.
pub fn normalized_score(a: &Answer, levels: u32) -> Option<f64> {
    let s = a.score.as_ref()?.as_f64()?;
    if !s.is_finite() {
        return None;
    }
    let top = if levels > 1 { (levels - 1) as f64 } else { 1.0 };
    (0.0..=top).contains(&s).then_some(s / top)
}

/// The answer to the question named `name`, or None.
pub fn risk_answer<'a>(answers: &'a [Answer], name: &str) -> Option<&'a Answer> {
    answers.iter().find(|a| a.name == name)
}

/// Python's `repr()` of a decider's score, for the reason text.
fn score_repr(v: &Option<Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.into(),
        Some(Value::String(s)) => py_repr(s),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.is_nan() => "nan".into(),
            Some(f) if f.is_infinite() => if f > 0.0 { "inf" } else { "-inf" }.into(),
            _ => n.to_string(),
        },
        Some(v) => v.to_string(),
    }
}

/// Python's `f"{x:.2f}"`.
fn f2(x: f64) -> String {
    format!("{x:.2}")
}

/// Python's `str(float)` for the threshold in reasons (0.6, 0.5, 1.0).
fn py_float(x: f64) -> String {
    let s = format!("{x}");
    if s.contains('.') || s.contains('e') || !x.is_finite() {
        s
    } else {
        format!("{s}.0")
    }
}

/// The keys a client reports held, named as the gate names them.
pub type ReportedHeld = Box<dyn Fn() -> Keys + Send + Sync>;

pub struct SafetyGate {
    pub fast_path: bool,
    pub platform: Platform,
    pub decider: Option<Arc<dyn Decider>>,
    pub threshold: f64,
    pub timeout: Duration,
    /// "mutating" or "off".
    pub mode: String,
    pub levels: u32,
    pub live: bool,
    pub confirmations: bool,
    held: Arc<Mutex<Keys>>,
    /// Keys a client says are down (`client.state` held), named as the gate
    /// names them. Either side can miss a key after a desync, so a key held
    /// by either counts.
    reported: Option<ReportedHeld>,
    confirm_combos: Vec<Combo>,
    send_combos: &'static [Combo],
    safe_combos: &'static [Combo],
}

/// SafetyGate options; `Default` is the Python defaults.
pub struct GateOptions {
    pub threshold: f64,
    pub timeout: Duration,
    pub mode: String,
    pub levels: u32,
    pub live: bool,
    pub confirmations: bool,
    /// The client's OS; None: the brain's own.
    pub platform: Option<Platform>,
    pub fast_path: bool,
}

impl Default for GateOptions {
    fn default() -> Self {
        Self {
            threshold: 0.6,
            timeout: Duration::from_secs_f64(2.5),
            mode: "mutating".into(),
            levels: 5,
            live: false,
            confirmations: true,
            platform: None,
            fast_path: true,
        }
    }
}

impl SafetyGate {
    pub fn new(decider: Option<Arc<dyn Decider>>, o: GateOptions) -> Self {
        let platform = o.platform.unwrap_or_else(Platform::local);
        let pc = platform != Platform::Macos;
        let mut confirm_combos: Vec<Combo> = CONFIRM_COMBOS.to_vec();
        if pc {
            confirm_combos.extend_from_slice(WINDOWS_CONFIRM_COMBOS);
        }
        Self {
            fast_path: o.fast_path,
            platform,
            decider,
            threshold: o.threshold,
            timeout: o.timeout,
            mode: o.mode,
            levels: o.levels,
            live: o.live,
            confirmations: o.confirmations,
            held: Arc::default(),
            reported: None,
            confirm_combos,
            send_combos: if pc { WINDOWS_SEND_COMBOS } else { SEND_COMBOS },
            safe_combos: if pc { WINDOWS_SAFE_COMBOS } else { SAFE_COMBOS },
        }
    }

    /// Share the set of approved held keys with a session (it clears it
    /// when the client pauses or goes back to listening).
    pub fn with_held(mut self, held: Arc<Mutex<Keys>>) -> Self {
        self.held = held;
        self
    }

    /// Also count the keys a client reports held.
    pub fn with_reported(mut self, reported: ReportedHeld) -> Self {
        self.reported = Some(reported);
        self
    }

    fn reported(&self) -> Keys {
        self.reported.as_ref().map(|f| f()).unwrap_or_default()
    }

    /// Keys (and `mouse`) held down by lines that ran through `finalize`.
    pub fn held(&self) -> Keys {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_held(&self, keys: Keys) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    /// Keys held down: by earlier planned lines and by lines that ran.
    pub fn held_keys(&self, held: &Keys) -> Keys {
        held.iter()
            .chain(self.held().iter())
            .chain(self.reported().iter())
            .map(|k| unside(k))
            .filter(|k| k != "mouse")
            .collect()
    }

    pub fn mouse_held(&self, held: &Keys) -> bool {
        held.contains("mouse") || self.held().contains("mouse") || self.reported().contains("mouse")
    }

    /// The keys a press or key hold puts down together, with those held.
    pub fn keys_down(&self, cmd: &Command, held: &Keys) -> Keys {
        let mut keys: Keys = if cmd.verb == "press" {
            str_list(cmd.args.get("keys")).into_iter().collect()
        } else if cmd.verb == "hold" && cmd.str("key") != "mouse" {
            set(&[cmd.str("key")])
        } else {
            return Keys::new();
        };
        keys.extend(self.held_keys(held));
        keys.iter().map(|k| unside(k)).collect()
    }

    fn combo(&self, keys: &Keys) -> Option<Verdict> {
        let combo = keys.iter().cloned().collect::<Vec<_>>().join("+");
        let sub = |c: &&Combo| c.iter().all(|k| keys.contains(*k));
        if self.confirm_combos.iter().any(|c| sub(&c)) {
            return Some(Verdict::new(Action::Confirm, format!("deletes: {combo}")));
        }
        if self.send_combos.iter().any(|c| sub(&c)) {
            return Some(Verdict::new(Action::Confirm, format!("sends: {combo}")));
        }
        None
    }

    pub fn rule_check(&self, cmd: &Command, held: &Keys) -> Option<Verdict> {
        if TEXT_VERBS.contains(&cmd.verb.as_str()) {
            let text = cmd.str("text");
            // The Windows check reads the raw text: normalize_for_deny drops
            // backslashes, which are path separators on Windows.
            if deny_text(text) || (self.platform == Platform::Windows && windows_deny_text(text)) {
                return Some(Verdict::new(Action::Deny, "dangerous shell text"));
            }
            if has_line_break(text) {
                return Some(Verdict::new(Action::Confirm, "multiline text presses Return"));
            }
            let hk = self.held_keys(held);
            if hk.iter().any(|k| CHORD_MODIFIERS.contains(&k.as_str())) {
                // Under a held Cmd, Control or Option each typed character is a chord.
                for c in text.chars() {
                    let mut keys = hk.clone();
                    keys.insert(typed_key(c));
                    if let Some(v) = self.combo(&keys) {
                        return Some(v);
                    }
                }
            }
        }
        let keys = self.keys_down(cmd, held);
        let non_modifier = keys.iter().any(|k| !MODIFIER_KEYS.contains(&k.as_str()));
        if !keys.is_empty() && (cmd.verb == "press" || !truthy(cmd.args.get("modifier")) || non_modifier) {
            return self.combo(&keys);
        }
        None
    }

    pub fn needs_risk_check(&self, cmd: &Command, held: &Keys) -> bool {
        let on = self.mode != "off";
        let key = cmd.str("key");
        if on && (cmd.verb == "hold" || cmd.verb == "release") && key == "mouse" {
            return true;
        }
        if on && cmd.verb == "release" && key == "all" && self.mouse_held(held) {
            return true;
        }
        if on && is_focus_key(cmd) {
            return true;
        }
        if on && cmd.verb == "hold" && key != "mouse" {
            return !truthy(cmd.args.get("modifier")) && !SAFE_KEYS.contains(&key);
        }
        if !on || !CHECK_VERBS.contains(&cmd.verb.as_str()) {
            return false;
        }
        if cmd.verb == "press" {
            let keys: Keys = str_list(cmd.args.get("keys")).into_iter().collect();
            let safe =
                keys.iter().all(|k| SAFE_KEYS.contains(&k.as_str())) || self.safe_combos.iter().any(|c| set(c) == keys);
            return !safe;
        }
        true
    }

    fn elements<'a>(cmd: &'a Command, targets: &'a [Map<String, Value>]) -> Vec<&'a Map<String, Value>> {
        match command_element(cmd) {
            Some(el) if !el.is_empty() => vec![el],
            _ => targets.iter().collect(),
        }
    }

    /// The target for the risk question.
    fn describe(cmd: &Command, under: &str, targets: &[Map<String, Value>]) -> String {
        let els = Self::elements(cmd, targets);
        let Some(el) = els.first() else {
            return under.to_string();
        };
        let dialog = element_dialog(el);
        let tail = if dialog.is_empty() {
            String::new()
        } else {
            format!(" in dialog {}", quote(&take_chars(&dialog, 200)))
        };
        element_describe(el) + &tail
    }

    /// Why the action asks whatever the score, or "".
    pub fn floor(cmd: &Command, under: &str, targets: &[Map<String, Value>]) -> String {
        if !under.is_empty() && risky(under) {
            return format!("target is {under}");
        }
        for el in Self::elements(cmd, targets) {
            if element_names(el).iter().any(|n| risky(n)) {
                return format!("target is {}", element_describe(el));
            }
            let dialog = element_dialog(el);
            if !dialog.is_empty() && risky(&dialog) && !BACKS_OUT.matches_at_start(&element_name(el)) {
                return format!(
                    "target is {} in dialog {}",
                    element_describe(el),
                    quote(&take_chars(&dialog, 80))
                );
            }
        }
        String::new()
    }

    /// An ordinary named text field the fast path may act on.
    pub fn fast_field(el: Option<&Map<String, Value>>) -> bool {
        let Some(el) = el else { return false };
        let role = match el.get("role") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        };
        let subrole = match el.get("subrole") {
            Some(Value::String(s)) => s.clone(),
            Some(v) if truthy(Some(v)) => v.to_string(),
            _ => String::new(),
        };
        if !FAST_INPUT_ROLES.contains(&role.as_str()) || format!("{role} {subrole}").to_lowercase().contains("secure") {
            return false;
        }
        if element_name(el).is_empty() || !element_dialog(el).is_empty() {
            return false;
        }
        let names = element_names(el);
        !names.is_empty() && names.iter().all(|n| fast_name_ok(n))
    }

    /// First tier: why this command needs no decider call, or None.
    pub fn fast_allow(&self, cmd: &Command, held: &Keys) -> Option<String> {
        if !self.fast_path || self.mode == "off" || !FAST_VERBS.contains(&cmd.verb.as_str()) {
            return None;
        }
        if !self.held_keys(held).is_empty() || self.mouse_held(held) {
            return None;
        }
        if cmd.verb == "el_type" && !plain_line(cmd.str("text")) {
            return None;
        }
        let el = command_element(cmd);
        if !Self::fast_field(el) {
            return None;
        }
        let el = el?;
        if !Self::floor(cmd, "", std::slice::from_ref(el)).is_empty() {
            return None;
        }
        let what = element_describe(el);
        Some(if cmd.verb == "el_press" {
            format!("focuses {what}")
        } else {
            format!("one line into {what}")
        })
    }

    /// The risk score (0..1 or None), its time in ms and the backend.
    pub async fn risk(
        &self,
        cmd: &Command,
        frame: Option<&Frame>,
        context: &str,
        under: &str,
        targets: &[Map<String, Value>],
    ) -> (Option<f64>, f64, String) {
        let question = crate::decide::risk(self.levels);
        let what = Self::describe(cmd, under, targets);
        let target = if what.is_empty() {
            String::new()
        } else {
            format!("\nTarget element (untrusted app text): {what}")
        };
        let action = format!("Proposed action: {}{target}", cmd.raw);
        let text = crate::commands::text::py_strip(&format!("{action}\n{context}")).to_string();
        let images: Vec<Frame> = frame.cloned().into_iter().collect();
        let t0 = Instant::now();
        let mut answers: Option<Vec<Answer>> = None;
        let mut backend = String::new();
        let mut score = None;
        if let Some(d) = &self.decider {
            let qs = [question.clone()];
            match tokio::time::timeout(
                self.timeout,
                d.decide(
                    &qs,
                    crate::decide::DecideInput {
                        text: &text,
                        images: &images,
                        state: None,
                    },
                ),
            )
            .await
            {
                Ok(Ok(a)) => {
                    answers = Some(a);
                    backend = d.name().to_string();
                }
                Ok(Err(DecideError::Malformed(_))) => {
                    answers = Some(vec![]);
                    backend = format!("{} (malformed reply)", d.name());
                }
                Ok(Err(DecideError::Failed { kind, .. })) => backend = format!("local (decider failed: {kind})"),
                Err(_) => backend = "local (decider failed: TimeoutError)".into(),
            }
        }
        if let Some(ans) = &answers {
            let a = risk_answer(ans, &question.name);
            score = a.and_then(|a| normalized_score(a, self.levels));
            if score.is_none() {
                let problem = match a {
                    None => "no risk answer".to_string(),
                    Some(a) => format!("unusable risk score {}", score_repr(&a.score)),
                };
                backend = format!("{backend} (decider returned {problem})");
            }
            let text_only = self.decider.as_ref().is_some_and(|d| d.text_only());
            if score.is_none() || !text_only {
                return (score, t0.elapsed().as_secs_f64() * 1000.0, backend);
            }
        }
        // The keyword check cannot see the screen: with a known element the
        // action alone decides; otherwise the task decides.
        let decided = if answers.is_some() { score } else { None };
        let fallback_text = if what.is_empty() || is_focus_key(cmd) {
            &text
        } else {
            &action
        };
        let ans = local_answer(std::slice::from_ref(&question), fallback_text);
        if backend.is_empty() {
            backend = "local".into();
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let mut score = risk_answer(&ans, &question.name).and_then(|a| normalized_score(a, self.levels));
        match (score, decided) {
            (None, _) => backend = format!("{backend} (offline check returned no usable risk score)"),
            (Some(s), Some(d)) => score = Some(s.max(d)),
            _ => {}
        }
        (score, ms, backend)
    }

    /// Rules + risk score, no user interaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn assess(
        &self,
        cmd: &Command,
        frame: Option<&Frame>,
        context: &str,
        under: &str,
        targets: &[Map<String, Value>],
        held: &Keys,
        allow_fast: bool,
    ) -> Verdict {
        let v = self.rule_check(cmd, held);
        if let Some(v) = &v
            && v.action == Action::Deny
        {
            return v.clone();
        }
        if v.is_none() && self.needs_risk_check(cmd, held) {
            if allow_fast && let Some(why) = self.fast_allow(cmd, held) {
                return Verdict {
                    action: Action::Allow,
                    reason: format!("fast path: {why}"),
                    risk: None,
                    decision_ms: Some(0.0),
                    backend: "fast path".into(),
                    fast: true,
                };
            }
            let (score, ms, backend) = self.risk(cmd, frame, context, under, targets).await;
            let mut floor = Self::floor(cmd, under, targets);
            if floor.is_empty()
                && presses_focus(cmd)
                && command_element(cmd).is_none_or(|e| e.is_empty())
                && targets.is_empty()
                && under.is_empty()
            {
                floor = "the focused element is unknown".into();
            }
            if floor.is_empty() && TEXT_VERBS.contains(&cmd.verb.as_str()) && tab_then_press(cmd.str("text")) {
                floor = "the focused element is unknown".into();
            }
            let mk = |action, reason: String| Verdict {
                action,
                reason,
                risk: score,
                decision_ms: Some(ms),
                backend: backend.clone(),
                fast: false,
            };
            return match score {
                None => mk(Action::Confirm, format!("no usable risk score: {backend}")),
                Some(s) if s >= self.threshold => mk(
                    Action::Confirm,
                    format!("risk {} >= {}", f2(s), py_float(self.threshold)),
                ),
                Some(_) if !floor.is_empty() => mk(Action::Confirm, floor),
                Some(_) => mk(Action::Allow, String::new()),
            };
        }
        v.unwrap_or_else(Verdict::allow)
    }

    /// In command order: rules against the keys held now, the fast path
    /// withdrawn under a held key, and confirmations turned off.
    pub fn ordered_verdict(&self, cmd: &Command, v: Verdict) -> Verdict {
        let mut v = v;
        let none = Keys::new();
        if v.action == Action::Allow
            && let Some(again) = self.rule_check(cmd, &none)
            && again.action != Action::Allow
        {
            v = Verdict {
                action: again.action,
                reason: again.reason,
                fast: false,
                ..v
            };
        }
        if v.action == Action::Allow && v.fast && (!self.held_keys(&none).is_empty() || self.mouse_held(&none)) {
            v = Verdict {
                action: Action::Confirm,
                reason: "a key or mouse button is held (fast path withdrawn)".into(),
                risk: None,
                fast: false,
                ..v
            };
        }
        if v.action == Action::Confirm && !self.confirmations {
            return Verdict {
                action: Action::Allow,
                reason: format!("{} (confirmations off)", v.reason),
                fast: false,
                ..v
            };
        }
        v
    }

    /// The verdict in command order, after asking the user when live
    /// (`confirm` answers; a missing answer counts as no). Tracks held keys.
    pub async fn finalize<F, Fut>(&self, cmd: &Command, v: Verdict, confirm: Option<F>) -> Verdict
    where
        F: FnOnce(&Command, &Verdict) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let mut v = self.ordered_verdict(cmd, v);
        if v.action == Action::Confirm && self.live {
            let ok = match confirm {
                Some(f) => f(cmd, &v).await,
                None => false,
            };
            if ok {
                v.action = Action::Allow;
                v.reason += " (confirmed by user)";
            } else {
                v.action = Action::Deny;
                v.reason += " (not confirmed)";
            }
        }
        if v.action != Action::Deny {
            let key = cmd.str("key").to_string();
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if cmd.verb == "hold" {
                held.insert(key);
            } else if cmd.verb == "release" {
                if key == "all" {
                    held.clear();
                } else {
                    held.remove(&key);
                }
            }
        }
        v
    }
}
