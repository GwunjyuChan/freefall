//! Line-command grammar, incremental parser and validation
//! (src/freefall/commands.py).
//!
//! One command per line; a line is executed as soon as its newline arrives.
//! The parser is lenient with what models actually write: bullets,
//! numbering, backticks, code fences, commas between numbers,
//! `click(10, 20)` and smart quotes are accepted. Prose lines that do not
//! start with a verb are ignored (kept in [`LineParser::prose`]).
//!
//! Results match the Python parser line for line: `tests/commands_parity.rs`
//! runs a corpus written by `scripts/gen_command_fixtures.py`.

pub mod draw;
pub use rustfall_llm::keys;
pub mod links;
pub mod text;

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use keys::{KeyHost, is_modifier, normalize_key, parse_combo};
use links::link_error;
use text::{clen, number, printable, py_repr, py_strip, quote, take_chars, unquote, unterminated_quote};

pub use text::quote as quote_text;

/// Every verb of the line grammar (commands.py VERBS).
pub const VERBS: &[&str] = &[
    "move",
    "click",
    "double",
    "drag",
    "scroll",
    "type",
    "press",
    "hold",
    "release",
    "wait",
    "inspect",
    "say",
    "done",
    "task",
    "note",
    "point",
    "focus",
    "open",
    "ink",
    "copy", // drawings:
    "box",
    "highlight",
    "circle",
    "ellipse",
    "line",
    "arrow",
    "stroke",
    "step",
    "label",
    "card",
    "text",
    "pen",
    "marker",
    "erase",
    "answer",
    "clear",
];

pub const VERB_ALIASES: &[(&str, &str)] = &[
    ("doubleclick", "double"),
    ("double_click", "double"),
    ("dblclick", "double"),
    ("rightclick", "click"),
    ("right_click", "click"),
    ("mouse_move", "move"),
    ("hover", "move"),
    ("key", "press"),
    ("hotkey", "press"),
    ("keypress", "press"),
    ("sleep", "wait"),
    ("finish", "done"),
    ("write", "type"),
    ("rect", "box"),
    ("rectangle", "box"),
    ("oval", "ellipse"),
    ("polyline", "stroke"),
    ("highlighter", "marker"),
    ("badge", "step"),
    ("eraser", "erase"),
    ("callout", "card"),
];

/// Element commands (internal verbs; the wire line is `press #N`, ...).
pub const ELEMENT_VERBS: &[&str] = &["el_press", "el_type", "el_focus"];
/// Commands that change the outside world.
pub const MUTATING: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "copy", "el_press", "el_type", "el_focus",
];
/// Guide mode shows, it never acts: these lines only answer, point, draw or look.
pub fn guide_verb(verb: &str) -> bool {
    matches!(
        verb,
        "say" | "done" | "note" | "task" | "wait" | "inspect" | "point_at" | "el_point"
    ) || draw::ALL_DRAW_VERBS.contains(&verb)
}
pub const POINTER: &[&str] = &["move", "click", "double", "drag", "scroll", "inspect"];
/// Lines with screenshot coordinates (grid conversion, stale checks).
pub fn coord_verb(verb: &str) -> bool {
    POINTER.contains(&verb) || matches!(verb, "point_at" | "circle" | "arrow" | "highlight" | "copy")
}
pub const RECT_VERBS: &[&str] = &["inspect", "highlight", "copy"];
pub const STRING_VERBS: &[&str] = &["type", "say", "done", "note", "point", "open"];
pub const MAX_WAIT_MS: i64 = 10_000;
pub const MIN_COPY_PX: i64 = 8;
pub const MAX_TYPE_CHARS: usize = 2_000;
pub const MAX_POINT_CHARS: usize = 200;
pub const MAX_OPEN_CHARS: usize = 200;
pub const MAX_LABEL_CHARS: usize = 120;
pub const MAX_ELEMENT_ID: i64 = 100_000;
pub const GRID: i64 = 1000;

pub fn is_verb(v: &str) -> bool {
    VERBS.contains(&v)
}

pub fn alias(v: &str) -> String {
    VERB_ALIASES
        .iter()
        .find(|(a, _)| *a == v)
        .map(|(_, c)| c.to_string())
        .unwrap_or_else(|| v.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub verb: String,
    pub args: Map<String, Value>,
    pub raw: String,
    pub index: usize,
    /// The line as the model wrote it, when `raw` was rewritten.
    pub source: Option<String>,
}

impl Command {
    pub fn new(verb: &str, args: Map<String, Value>, raw: &str, index: usize) -> Self {
        Self {
            verb: verb.into(),
            args,
            raw: raw.into(),
            index,
            source: None,
        }
    }

    pub fn as_written(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.raw)
    }

    pub fn int(&self, k: &str) -> i64 {
        self.args.get(k).and_then(Value::as_i64).unwrap_or(0)
    }

    pub fn str(&self, k: &str) -> &str {
        self.args.get(k).and_then(Value::as_str).unwrap_or("")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rejected {
    pub raw: String,
    pub reason: String,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Command(Command),
    Rejected(Rejected),
}

/// The accessibility table the model was shown this turn.
pub trait Elements: Sync {
    fn get(&self, n: i64) -> Option<&Map<String, Value>>;
    /// The table's id, carried with element commands.
    fn table(&self) -> Value {
        Value::Null
    }
}

impl Elements for std::collections::BTreeMap<i64, Map<String, Value>> {
    fn get(&self, n: i64) -> Option<&Map<String, Value>> {
        std::collections::BTreeMap::get(self, &n)
    }
}

const NAME_KEYS: &[&str] = &["title", "label", "placeholder", "help", "id"];

/// The element's visible name: title, label, placeholder, help, then id.
pub fn element_name(el: &Map<String, Value>) -> String {
    NAME_KEYS
        .iter()
        .filter_map(|k| el.get(*k).and_then(Value::as_str))
        .map(py_strip)
        .find(|v| !v.is_empty())
        .unwrap_or("")
        .to_string()
}

fn str_field<'a>(el: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    el.get(k).and_then(Value::as_str)
}

/// AXButton -> button, AXTextField -> textfield.
pub fn element_role(el: &Map<String, Value>) -> String {
    let r = match el.get("role") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | Some(Value::Bool(false)) | None => String::new(),
        Some(v) => v.to_string(),
    };
    let r = r.strip_prefix("AX").unwrap_or(&r).to_lowercase();
    if r.is_empty() { "element".into() } else { r }
}

/// `button "Send"`; an unnamed element by its nearest named ancestor
/// (`button in "Message actions"`). Untrusted app text, name capped at 80.
pub fn element_describe(el: &Map<String, Value>) -> String {
    let name = element_name(el);
    if !name.is_empty() {
        return format!("{} {}", element_role(el), quote(&take_chars(&name, 80)));
    }
    if let Some(a) = str_field(el, "ancestor").map(py_strip).filter(|a| !a.is_empty()) {
        return format!("{} in {}", element_role(el), quote(&take_chars(a, 80)));
    }
    element_role(el)
}

/// Every name the element goes by (title, label, placeholder, help, id), or
/// its nearest named ancestor when it has none of its own.
pub fn element_names(el: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = NAME_KEYS
        .iter()
        .filter_map(|k| str_field(el, k).map(py_strip))
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect();
    if out.is_empty()
        && let Some(a) = str_field(el, "ancestor").map(py_strip).filter(|a| !a.is_empty())
    {
        out.push(a.to_string());
    }
    out
}

/// The title and text of the dialog, sheet or alert the element sits in, or "".
pub fn element_dialog(el: &Map<String, Value>) -> String {
    str_field(el, "dialog").map(py_strip).unwrap_or("").to_string()
}

/// Verbs whose command carries an element of the table.
pub fn element_ref_verb(verb: &str) -> bool {
    ELEMENT_VERBS.contains(&verb) || verb == "el_point" || draw::ELEMENT_DRAW_VERBS.contains(&verb)
}

pub fn command_element(cmd: &Command) -> Option<&Map<String, Value>> {
    if element_ref_verb(&cmd.verb) {
        cmd.args.get("element").and_then(Value::as_object)
    } else {
        None
    }
}

/// What an element id stands for (`button "Send"`), or "".
pub fn element_text(cmd: &Command) -> String {
    command_element(cmd).map(element_describe).unwrap_or_default()
}

/// The line plus what an element id stands for: `press #12 (button "Send")`.
pub fn describe_command(cmd: &Command) -> String {
    let what = element_text(cmd);
    if what.is_empty() {
        cmd.raw.clone()
    } else {
        format!("{} ({what})", cmd.raw)
    }
}

static NUM_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+(?:\.\d+)?").unwrap());
static PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\s\x1c-\x1f]*(?:[-*•>]+[\s\x1c-\x1f]*|\d+[.)][\s\x1c-\x1f]+|`+)?").unwrap());
static CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^([A-Za-z_]+)\((.*)\)[\s\x1c-\x1f]*;?$").unwrap());
static VERB_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^([A-Za-z_]+)\b(.*)$").unwrap());
static ELEMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^#(\d{1,6})\b(.*)$").unwrap());
static POINT_XY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^(-?\d+(?:\.\d+)?)[\s\x1c-\x1f,]+(-?\d+(?:\.\d+)?)(.*)$").unwrap());
static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\x1c-\x1f,]+").unwrap());
static CLICK_N: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^x[1-3]$").unwrap());
static TASK_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,18}$").unwrap());
static FENCE_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+$").unwrap());

fn smart(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{201c}' | '\u{201d}' | '\u{201e}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            c => c,
        })
        .collect()
}

/// commands.py `_clean`.
pub fn clean(line: &str) -> String {
    let s = smart(line);
    let s = py_strip(&s);
    let s = PREFIX.replace(s, "").into_owned();
    let s = py_strip(s.trim_end_matches('`')).to_string();
    CALL.replace(&s, "$1 $2").into_owned()
}

fn nums(tokens: &[&str], n: usize) -> Option<Vec<i64>> {
    if tokens.len() < n {
        return None;
    }
    tokens[..n].iter().map(|t| number(t)).collect()
}

/// An optional quoted label after a point: "" when absent, None when the
/// tail is not one short quoted string.
fn label(tail: &str) -> Option<String> {
    let mut tail = py_strip(tail);
    if let Some(t) = tail.strip_prefix(':') {
        tail = py_strip(t);
    }
    if tail.is_empty() {
        return Some(String::new());
    }
    let c: Vec<char> = tail.chars().collect();
    if !(c.len() >= 2 && (c[0] == '"' || c[0] == '\'') && c[c.len() - 1] == c[0]) {
        return None;
    }
    let text = text::squash(&unquote(tail));
    (clen(&text) <= MAX_LABEL_CHARS && printable(&text)).then_some(text)
}

fn quoted(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    c.len() >= 2 && (c[0] == '"' || c[0] == '\'') && c[c.len() - 1] == c[0]
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn element_line(
    verb: &str,
    verb_raw: &str,
    verb_word: &str,
    rest: &str,
    raw: &str,
    index: usize,
    elements: Option<&dyn Elements>,
) -> Option<Parsed> {
    let bad = |reason: String| {
        Some(Parsed::Rejected(Rejected {
            raw: raw.into(),
            reason,
            index,
        }))
    };
    let Some(m) = ELEMENT.captures(rest) else {
        return if verb_word.starts_with(|c: char| c.is_ascii_uppercase()) {
            None
        } else {
            bad(format!("{verb} needs #N (an element id from the table)"))
        };
    };
    let n: i64 = text::int(&m[1]).unwrap_or(0);
    let tail = py_strip(&m[2]).to_string();
    if !(1..=MAX_ELEMENT_ID).contains(&n) {
        return bad(format!("no element #{n} in the table"));
    }
    let mut text = None;
    let mut lbl = None;
    let kind;
    if verb == "point" {
        match label(&tail) {
            Some(l) => lbl = Some(l),
            None => return bad("point #N takes an optional quoted label: point #N \"label\"".into()),
        }
        kind = "el_point";
    } else if verb == "press" || verb == "click" {
        if matches!(verb_raw, "rightclick" | "right_click") || !tail.is_empty() {
            return bad("press #N takes no options; use coordinates for right or multiple clicks".into());
        }
        kind = "el_press";
    } else if verb == "focus" {
        if !tail.is_empty() {
            return bad("focus #N takes no options".into());
        }
        kind = "el_focus";
    } else {
        let mut t = tail.as_str();
        if let Some(x) = t.strip_prefix(':') {
            t = py_strip(x);
        }
        if !quoted(t) {
            return bad("type #N needs quoted text: type #N \"text\"".into());
        }
        let s = unquote(t);
        if s.is_empty() {
            return bad("type needs text".into());
        }
        if clen(&s) > MAX_TYPE_CHARS {
            return bad(format!("type text longer than {MAX_TYPE_CHARS} chars"));
        }
        text = Some(s);
        kind = "el_type";
    }
    let Some(elements) = elements else {
        return bad("no element table this turn; use coordinates".into());
    };
    let Some(el) = elements.get(n) else {
        return bad(format!("no element #{n} in the table"));
    };
    if kind != "el_focus" && kind != "el_point" && el.get("enabled") == Some(&Value::Bool(false)) {
        return bad(format!("element #{n} is disabled"));
    }
    let mut args = obj(json!({"el": n, "element": el, "table": elements.table()}));
    let line = if kind == "el_point" {
        let l = lbl.unwrap_or_default();
        args.insert(
            "label".into(),
            json!(if l.is_empty() {
                take_chars(&element_name(el), MAX_LABEL_CHARS)
            } else {
                l.clone()
            }),
        );
        format!("point #{n}")
            + &if l.is_empty() {
                String::new()
            } else {
                format!(" {}", quote(&l))
            }
    } else if let Some(t) = text {
        let line = format!("type #{n} {}", quote(&t));
        args.insert("text".into(), json!(t));
        line
    } else {
        format!("{} #{n}", if kind == "el_focus" { "focus" } else { "press" })
    };
    let source = (raw != line).then(|| raw.to_string());
    Some(Parsed::Command(Command {
        verb: kind.into(),
        args,
        raw: line,
        index,
        source,
    }))
}

/// Where the screenshot ends: points must be inside it.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub width: Option<i64>,
    pub height: Option<i64>,
}

impl Bounds {
    pub fn inside(&self, x: i64, y: i64) -> bool {
        match (self.width, self.height) {
            (Some(w), Some(h)) => (0..w).contains(&x) && (0..h).contains(&y),
            _ => x >= 0 && y >= 0,
        }
    }
}

/// Parse one line. Returns None for blank lines and prose.
pub fn parse_line(
    line: &str,
    bounds: Bounds,
    index: usize,
    elements: Option<&dyn Elements>,
    host: KeyHost,
) -> Option<Parsed> {
    let s = clean(line);
    if s.is_empty() || s.starts_with('#') || s.starts_with("//") {
        return None;
    }
    let m = VERB_RE.captures(&s)?;
    let verb_word = m[1].to_string();
    let verb_raw = verb_word.to_lowercase();
    let mut verb = alias(&verb_raw);
    if !is_verb(&verb) {
        return None;
    }
    let mut rest = py_strip(&m[2]).to_string();
    let raw = s.clone();
    let upper = verb_word.starts_with(|c: char| c.is_ascii_uppercase());
    let bad = |reason: String| {
        Some(Parsed::Rejected(Rejected {
            raw: raw.clone(),
            reason,
            index,
        }))
    };
    let cmd = |verb: &str, args: Value| Some(Parsed::Command(Command::new(verb, obj(args), &raw, index)));

    if verb == "ink" {
        let sub = VERB_RE.captures(&rest).map(|c| (c[1].to_string(), c[2].to_string()));
        let sub_verb = sub.as_ref().map(|(v, _)| alias(&v.to_lowercase())).unwrap_or_default();
        if !draw::DRAW_VERBS.contains(&sub_verb.as_str()) {
            return if upper {
                None
            } else {
                bad("ink needs a shape: box, circle, arrow, line, pen, clear...".into())
            };
        }
        rest = py_strip(&sub.map(|(_, r)| r).unwrap_or_default()).to_string();
        verb = sub_verb;
    }

    if verb == "focus" || (matches!(verb.as_str(), "press" | "click" | "type" | "point") && rest.starts_with('#')) {
        return element_line(&verb, &verb_raw, &verb_word, &rest, &raw, index, elements);
    }

    if verb == "point" && NUM_PREFIX.is_match(&rest) {
        let pm = POINT_XY.captures(&rest);
        let xy = pm.as_ref().and_then(|p| nums(&[&p[1], &p[2]], 2));
        let Some(xy) = xy else {
            return bad("point needs X Y: point X Y \"label\"".into());
        };
        if !bounds.inside(xy[0], xy[1]) {
            return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
        }
        let Some(l) = label(&pm.unwrap()[3]) else {
            return bad("point X Y takes an optional quoted label: point X Y \"label\"".into());
        };
        return cmd("point_at", json!({"x": xy[0], "y": xy[1], "label": l}));
    }

    if draw::DRAW_VERBS.contains(&verb.as_str()) {
        return draw::parse(&verb, &verb_word, &rest, &raw, index, bounds, elements);
    }

    if STRING_VERBS.contains(&verb.as_str()) {
        if !quoted(&rest) && upper {
            return None; // "Type the query into..." is prose
        }
        if let Some(r) = rest.strip_prefix(':') {
            rest = py_strip(r).to_string();
        }
        if unterminated_quote(&rest) {
            return bad("unterminated quoted string".into());
        }
        let text = unquote(&rest);
        if verb == "type" && text.is_empty() {
            return bad("type needs text".into());
        }
        if verb == "type" && clen(&text) > MAX_TYPE_CHARS {
            return bad(format!("type text longer than {MAX_TYPE_CHARS} chars"));
        }
        if verb == "point" && !(!py_strip(&text).is_empty() && clen(&text) <= MAX_POINT_CHARS && printable(&text)) {
            return bad(format!(
                "point needs one short instruction (1-{MAX_POINT_CHARS} printable chars)"
            ));
        }
        if verb == "open" {
            if !(!py_strip(&text).is_empty() && clen(&text) <= MAX_OPEN_CHARS && printable(&text)) {
                return bad(format!(
                    "open needs an app, folder or link (1-{MAX_OPEN_CHARS} printable chars)"
                ));
            }
            if let Some(e) = link_error(&text) {
                return bad(e.into());
            }
        }
        return cmd(&verb, json!({"text": text}));
    }

    let tokens: Vec<&str> = SPLIT.split(&rest).filter(|t| !t.is_empty()).collect();
    let first_numeric = tokens.first().is_some_and(|t| NUM_PREFIX.is_match(t));

    match verb.as_str() {
        "move" | "double" => {
            let Some(xy) = nums(&tokens, 2) else {
                return if first_numeric {
                    bad(format!("{verb} needs X Y"))
                } else {
                    None
                };
            };
            if !bounds.inside(xy[0], xy[1]) {
                return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
            }
            cmd(&verb, json!({"x": xy[0], "y": xy[1]}))
        }
        "click" => {
            let Some(xy) = nums(&tokens, 2) else {
                return if first_numeric {
                    bad("click needs X Y".into())
                } else {
                    None
                };
            };
            if !bounds.inside(xy[0], xy[1]) {
                return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
            }
            let mut button = if matches!(verb_raw.as_str(), "rightclick" | "right_click") {
                "right"
            } else {
                "left"
            }
            .to_string();
            let mut count = 1;
            for t in &tokens[2..] {
                let tl = t.to_lowercase();
                if matches!(tl.as_str(), "left" | "right" | "middle") {
                    button = tl;
                } else if CLICK_N.is_match(&tl) {
                    count = text::int(&tl[1..]).unwrap_or(1);
                } else {
                    return bad(format!("unknown click option {}", py_repr(t)));
                }
            }
            cmd(
                "click",
                json!({"x": xy[0], "y": xy[1], "button": button, "count": count}),
            )
        }
        "drag" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("drag needs X1 Y1 X2 Y2".into());
            };
            if !(bounds.inside(v[0], v[1]) && bounds.inside(v[2], v[3])) {
                return bad("drag point outside screenshot".into());
            }
            cmd("drag", json!({"x1": v[0], "y1": v[1], "x2": v[2], "y2": v[3]}))
        }
        "scroll" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("scroll needs X Y DX DY".into());
            };
            if !bounds.inside(v[0], v[1]) {
                return bad("scroll point outside screenshot".into());
            }
            cmd("scroll", json!({"x": v[0], "y": v[1], "dx": v[2], "dy": v[3]}))
        }
        "inspect" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("inspect needs X Y W H".into());
            };
            if v[2] <= 0 || v[3] <= 0 {
                return bad("inspect needs positive W H".into());
            }
            cmd("inspect", json!({"x": v[0], "y": v[1], "w": v[2], "h": v[3]}))
        }
        "copy" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("copy needs X Y W H".into());
            };
            if v[2] < MIN_COPY_PX || v[3] < MIN_COPY_PX {
                return bad(format!("copy needs W and H of at least {MIN_COPY_PX}"));
            }
            if !bounds.inside(v[0], v[1]) {
                return bad("copy region starts outside screenshot".into());
            }
            cmd("copy", json!({"x": v[0], "y": v[1], "w": v[2], "h": v[3]}))
        }
        "press" => {
            if tokens.is_empty() {
                return bad("press needs KEY[+KEY]".into());
            }
            let combo = if rest.contains('+') {
                parse_combo(&rest.replace(' ', ""), host)
            } else {
                parse_combo(tokens[0], host)
            };
            match combo {
                None => bad(format!("unknown key in {}", py_repr(&rest))),
                Some(keys) => cmd("press", json!({"keys": keys})),
            }
        }
        "hold" | "release" => {
            if tokens.is_empty() {
                return bad(format!("{verb} needs KEY"));
            }
            if tokens[0].to_lowercase() == "mouse" {
                let button = tokens.get(1).map(|b| b.to_lowercase()).unwrap_or_else(|| "left".into());
                if !matches!(button.as_str(), "left" | "right" | "middle") {
                    return bad(format!("unknown mouse button {}", py_repr(tokens[1])));
                }
                return cmd(&verb, json!({"key": "mouse", "button": button, "modifier": false}));
            }
            match normalize_key(tokens[0], host) {
                None if verb == "release" && tokens[0].to_lowercase() == "all" => cmd("release", json!({"key": "all"})),
                None => bad(format!("unknown key {}", py_repr(tokens[0]))),
                Some(key) => {
                    let modifier = is_modifier(&key);
                    cmd(&verb, json!({"key": key, "modifier": modifier}))
                }
            }
        }
        "wait" => {
            let Some(v) = nums(&tokens, 1) else {
                return bad("wait needs MS".into());
            };
            if !(0..=MAX_WAIT_MS).contains(&v[0]) {
                return bad(format!("wait must be 0-{MAX_WAIT_MS} ms"));
            }
            cmd("wait", json!({"ms": v[0]}))
        }
        "task" => {
            let (sub, tail) = rest.split_once(' ').unwrap_or((&rest, ""));
            let sub = sub.to_lowercase();
            match sub.as_str() {
                "add" => {
                    if unterminated_quote(tail) {
                        return bad("unterminated quoted string".into());
                    }
                    let text = unquote(tail);
                    if text.is_empty() {
                        return bad("task add needs text".into());
                    }
                    cmd("task", json!({"op": "add", "text": text}))
                }
                "activate" | "done" => {
                    let tid = py_strip(tail).trim_matches('"');
                    if !TASK_ID.is_match(tid) {
                        return bad(format!("task {sub} needs a numeric ID"));
                    }
                    cmd("task", json!({"op": sub, "id": tid.parse::<i64>().unwrap_or(0)}))
                }
                _ => bad("task needs add|activate|done".into()),
            }
        }
        _ => None,
    }
}

// ------------------------------------------------------------- coordinates

/// How a model writes X and Y.
pub use rustfall_llm::CoordinateSpace;

/// 0-1000 grid -> [0, size - 1] pixels (same rule as Gemini computer use).
pub fn grid_to_px(value: i64, size: i64) -> i64 {
    let v = value.clamp(0, GRID - 1);
    ((v as f64 / GRID as f64 * size as f64) as i64).clamp(0, (size - 1).max(0))
}

/// A width or height on the grid -> pixels, at least 1.
pub fn grid_len_to_px(value: i64, size: i64) -> i64 {
    ((value.clamp(0, GRID) as f64 / GRID as f64 * size as f64).round_ties_even() as i64).max(1)
}

/// Python `round((width + height) / 2)`.
pub fn mean_side(width: i64, height: i64) -> i64 {
    ((width + height) as f64 / 2.0).round_ties_even() as i64
}

/// Canonical line for a pointer command (used after a coordinate change).
pub fn format_command(cmd: &Command) -> String {
    if draw::ALL_DRAW_VERBS.contains(&cmd.verb.as_str()) {
        return draw::format_line(cmd);
    }
    let a = |k: &str| cmd.int(k);
    match cmd.verb.as_str() {
        "move" | "double" => format!("{} {} {}", cmd.verb, a("x"), a("y")),
        "click" => {
            let n = a("count");
            let tail = format!(" {}", cmd.str("button")) + &if n > 1 { format!(" x{n}") } else { String::new() };
            format!("click {} {}{tail}", a("x"), a("y"))
        }
        "drag" => format!("drag {} {} {} {}", a("x1"), a("y1"), a("x2"), a("y2")),
        "scroll" => format!("scroll {} {} {} {}", a("x"), a("y"), a("dx"), a("dy")),
        v if RECT_VERBS.contains(&v) => format!("{v} {} {} {} {}", a("x"), a("y"), a("w"), a("h")),
        "point_at" => {
            let l = cmd.str("label");
            format!("point {} {}", a("x"), a("y"))
                + &if l.is_empty() {
                    String::new()
                } else {
                    format!(" {}", quote(l))
                }
        }
        _ => cmd.raw.clone(),
    }
}

/// A command written on the 0-1000 grid, converted to frame pixels. Points,
/// inspect and highlight sizes are scaled; scroll amounts stay as they are.
pub fn grid_to_frame(cmd: Command, width: i64, height: i64) -> Parsed {
    if draw::ALL_DRAW_VERBS.contains(&cmd.verb.as_str()) {
        return draw::to_frame(cmd, width, height);
    }
    let coord = POINTER.contains(&cmd.verb.as_str()) || matches!(cmd.verb.as_str(), "point_at" | "copy");
    if !coord {
        return Parsed::Command(cmd);
    }
    let mut out = cmd.clone();
    for (kx, ky) in [("x", "y"), ("x1", "y1"), ("x2", "y2")] {
        if out.args.contains_key(kx) {
            let (x, y) = (grid_to_px(cmd.int(kx), width), grid_to_px(cmd.int(ky), height));
            out.args.insert(kx.into(), json!(x));
            out.args.insert(ky.into(), json!(y));
        }
    }
    if RECT_VERBS.contains(&cmd.verb.as_str()) {
        out.args.insert("w".into(), json!(grid_len_to_px(cmd.int("w"), width)));
        out.args.insert("h".into(), json!(grid_len_to_px(cmd.int("h"), height)));
    }
    out.source = Some(cmd.raw.clone());
    out.raw = format_command(&out);
    Parsed::Command(out)
}

/// Feed streamed text; get complete, validated commands back immediately.
pub struct LineParser<'a> {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub space: CoordinateSpace,
    pub elements: Option<&'a dyn Elements>,
    pub host: KeyHost,
    buffer: String,
    pub count: usize,
    in_fence: bool,
    pub prose: Vec<String>,
}

impl<'a> LineParser<'a> {
    pub fn new(
        width: Option<i64>,
        height: Option<i64>,
        space: CoordinateSpace,
        elements: Option<&'a dyn Elements>,
        host: KeyHost,
    ) -> Result<Self, String> {
        if space == CoordinateSpace::Norm1000 && !matches!((width, height), (Some(w), Some(h)) if w > 0 && h > 0) {
            return Err(format!(
                "norm1000 needs the frame width and height, got {width:?}x{height:?}"
            ));
        }
        Ok(Self {
            width,
            height,
            space,
            elements,
            host,
            buffer: String::new(),
            count: 0,
            in_fence: false,
            prose: vec![],
        })
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<Parsed> {
        self.buffer.push_str(chunk);
        let mut out = Vec::new();
        while let Some(i) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=i).collect();
            out.extend(self.line(&line[..line.len() - 1]));
        }
        out
    }

    /// Text after the last complete line.
    pub fn pending(&self) -> &str {
        &self.buffer
    }

    pub fn flush(&mut self) -> Vec<Parsed> {
        let line = std::mem::take(&mut self.buffer);
        if py_strip(&line).is_empty() {
            vec![]
        } else {
            self.line(&line).into_iter().collect()
        }
    }

    fn line(&mut self, line: &str) -> Option<Parsed> {
        let stripped = py_strip(line).to_string();
        let mut line = line.to_string();
        if stripped.starts_with("```") {
            self.in_fence = !self.in_fence;
            let rest = py_strip(stripped.trim_start_matches('`')).to_string();
            if rest.is_empty() || (FENCE_TAG.is_match(&rest) && !is_verb(&rest.to_lowercase())) {
                return None;
            }
            line = rest;
        }
        let p = if self.space == CoordinateSpace::Norm1000 {
            let b = Bounds {
                width: Some(GRID + 1),
                height: Some(GRID + 1),
            };
            match parse_line(&line, b, self.count, self.elements, self.host) {
                Some(Parsed::Command(c)) => Some(grid_to_frame(c, self.width.unwrap_or(0), self.height.unwrap_or(0))),
                other => other,
            }
        } else {
            parse_line(
                &line,
                Bounds {
                    width: self.width,
                    height: self.height,
                },
                self.count,
                self.elements,
                self.host,
            )
        };
        match p {
            None => {
                if !stripped.is_empty() {
                    self.prose.push(stripped);
                }
                None
            }
            Some(p) => {
                self.count += 1;
                Some(p)
            }
        }
    }
}

/// Parse a whole reply.
pub fn parse_all(
    text: &str,
    width: Option<i64>,
    height: Option<i64>,
    space: CoordinateSpace,
    elements: Option<&dyn Elements>,
    host: KeyHost,
) -> Result<Vec<Parsed>, String> {
    let mut p = LineParser::new(width, height, space, elements, host)?;
    let mut out = p.feed(text);
    out.extend(p.flush());
    Ok(out)
}
