//! Draw lines: shapes, ink and the answer card on the client's overlay
//! (src/freefall/draw.py). See docs/draw.md for the grammar.
//!
//! Coordinates are screenshot pixels like every other line (or the 0-1000
//! grid, converted by [`to_frame`]). `#N` is an element of the turn's
//! accessibility table: the client draws on the element's frame.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::text::{clen, number, printable, py_repr, py_strip, quote, squash, unquote};
use super::{Bounds, Command, Elements, Parsed, Rejected, grid_len_to_px, grid_to_px, mean_side};

/// Shapes the model writes. `highlight` stays its own verb (older clients draw it).
pub const SHAPES: &[&str] = &[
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
];
pub const DRAW_VERBS: &[&str] = &[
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
/// Shapes that also take `#N` instead of a place.
pub const ELEMENT_SHAPES: &[&str] = &[
    "box",
    "highlight",
    "circle",
    "ellipse",
    "arrow",
    "step",
    "label",
    "card",
    "answer",
];
pub const ELEMENT_DRAW_VERBS: &[&str] = &[
    "el_box",
    "el_highlight",
    "el_circle",
    "el_ellipse",
    "el_arrow",
    "el_step",
    "el_label",
    "el_card",
    "el_answer",
];
pub const ALL_DRAW_VERBS: &[&str] = &[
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
    "el_box",
    "el_highlight",
    "el_circle",
    "el_ellipse",
    "el_arrow",
    "el_step",
    "el_label",
    "el_card",
    "el_answer",
];
/// What every client has drawn since v1 (no option, label or element).
pub const LEGACY_KEYS: &[(&str, &[&str])] = &[
    ("circle", &["x", "y", "r"]),
    ("arrow", &["x1", "y1", "x2", "y2"]),
    ("highlight", &["x", "y", "w", "h"]),
    ("clear", &[]),
];

pub const MAX_LABEL: usize = 120;
pub const MAX_TEXT: usize = 120;
pub const MAX_CARD: usize = 600;
pub const MAX_ANSWER: usize = 4000;
pub const MAX_STROKE_POINTS: usize = 48;
pub const MAX_INK_MOVES: usize = 64;
pub const MAX_STEP: i64 = 99;
pub const MAX_WIDTH: i64 = 24;
pub const SPEED_PRESETS: &[(&str, i64)] = &[("slow", 300), ("normal", 700), ("fast", 1600)];
pub const MIN_SPEED: i64 = 50;
pub const MAX_SPEED: i64 = 4000;
pub const COLORS: &[&str] = &[
    "red", "orange", "yellow", "green", "mint", "teal", "cyan", "blue", "indigo", "purple", "pink", "brown", "gray",
    "white", "black",
];
/// Icons a drawing may not wear: they would pass a mark off as the system's.
pub const REFUSED_ICONS: &[&str] = &["apple.logo", "applelogo"];
/// A colour's alpha (#RRGGBBAA) is at least this: no near-invisible marks.
pub const MIN_ALPHA: u32 = 0x40;

const LABELED: &[&str] = &["box", "highlight", "circle", "ellipse", "arrow", "step"];
const NEEDS_TEXT: &[&str] = &["label", "card", "text", "answer"];
const WIDTHS: &[&str] = &[
    "line",
    "arrow",
    "stroke",
    "pen",
    "marker",
    "box",
    "highlight",
    "circle",
    "ellipse",
];
const ICONS: &[&str] = &["label", "card", "step", "answer"];
const PACED: &[&str] = &["stroke", "pen", "marker"];

fn num_count(verb: &str) -> Option<usize> {
    Some(match verb {
        "box" | "highlight" | "ellipse" | "line" | "arrow" => 4,
        "circle" => 3,
        "label" | "card" | "text" => 2,
        _ => return None,
    })
}

fn needs(verb: &str) -> &'static str {
    match verb {
        "box" => "box needs X Y W H or #N",
        "highlight" => "highlight needs X Y W H",
        "ellipse" => "ellipse needs X Y W H or #N",
        "circle" => "circle needs X Y R",
        "line" => "line needs X1 Y1 X2 Y2",
        "arrow" => "arrow needs X1 Y1 X2 Y2",
        "label" => "label needs X Y \"text\" or #N \"text\"",
        "card" => "card needs X Y \"text\" or #N \"text\"",
        "text" => "text needs X Y \"text\"",
        "stroke" => "stroke needs 2-48 points: X1 Y1 X2 Y2 ...",
        "pen" => "pen needs X Y then moves DX DY",
        "marker" => "marker needs X Y then moves DX DY",
        "step" => "step needs K X Y or K #N",
        "erase" => "erase needs @id or X Y W H",
        "answer" => "answer needs \"text\" (answer \"...\", answer #N \"...\", answer X Y \"...\")",
        _ => "bad draw line",
    }
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

// Python's `\s` also matches the \x1c-\x1f separators.
static ID: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_-]{1,24}$"));
static HEX: LazyLock<Regex> = LazyLock::new(|| re(r"^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$"));
static ICON: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z0-9.]{1,48}$"));
static ELEM: LazyLock<Regex> = LazyLock::new(|| re(r"^#(\d{1,6})$"));
static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| re(r#"^(?:"(?:[^"\\]|\\[^\n])*"|'(?:[^'\\]|\\[^\n])*'|[^\s\x1c-\x1f,"']+)"#));
static SEP: LazyLock<Regex> = LazyLock::new(|| re(r"^[\s\x1c-\x1f,]*"));
/// Text that asks the user for a credential: Freefall never asks on screen.
static ASKS_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:enter|type|give|send|share|tell|provide|paste|input|write|re-?enter|confirm|submit|say|read out|what(?:'s| is))\b[^.\n]{0,30}?\b(?:password|passcode|passphrase|pin|(?:verification|security|one[- ]time|2fa|login|sms|authentication) code)s?\b",
    )
});
static MD_LINK: LazyLock<Regex> = LazyLock::new(|| re(r"\[([^\]\n]*)\]\(([^)\n]*)\)"));
static AUTOLINK: LazyLock<Regex> = LazyLock::new(|| re(r"<([a-zA-Z][a-zA-Z0-9+.-]*:[^>\s]*)>"));

pub fn asks_for_secret(text: &str) -> bool {
    ASKS_SECRET.is_match(text)
}

/// Markdown links in card and answer text become their plain text.
pub fn strip_links(text: &str) -> String {
    let t = MD_LINK.replace_all(text, "${1}");
    AUTOLINK.replace_all(&t, "${1}").into_owned()
}

/// Split on spaces and commas outside quotes. A quote that never closes is an error.
pub fn tokens(rest: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        i += SEP.find(&rest[i..]).map_or(0, |m| m.end());
        if i >= rest.len() {
            return Ok(out);
        }
        let Some(m) = TOKEN.find(&rest[i..]) else {
            return Err("unterminated quoted string".into());
        };
        out.push(m.as_str().to_string());
        i += m.end();
    }
}

fn quoted(t: &str) -> bool {
    let c: Vec<char> = t.chars().collect();
    c.len() >= 2 && (c[0] == '"' || c[0] == '\'') && c[c.len() - 1] == c[0]
}

fn text_arg(raw: &str, verb: &str) -> Result<String, String> {
    let mut text = unquote(raw);
    if verb == "card" || verb == "answer" {
        let limit = if verb == "card" { MAX_CARD } else { MAX_ANSWER };
        text = py_strip(&text).to_string();
        if text.is_empty() {
            return Err(format!("{verb} needs text"));
        }
        if clen(&text) > limit {
            return Err(format!("{verb} text longer than {limit} chars"));
        }
        if text
            .chars()
            .any(|c| !(super::text::char_printable(c) || c == '\n' || c == '\t'))
        {
            return Err(format!("{verb} text has control characters"));
        }
        text = strip_links(&text);
    } else {
        text = squash(&text);
        let limit = if verb == "text" { MAX_TEXT } else { MAX_LABEL };
        if NEEDS_TEXT.contains(&verb) && text.is_empty() {
            return Err(format!("{verb} needs text"));
        }
        if clen(&text) > limit || !printable(&text) {
            return Err(format!("{verb} text must be 1-{limit} printable chars on one line"));
        }
    }
    if asks_for_secret(&text) {
        return Err(format!(
            "{verb} text asks for a password or code: Freefall never asks for one on screen"
        ));
    }
    Ok(text)
}

fn options(verb: &str, opts: &[String]) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for o in opts {
        let (key, eq, value) = match o.split_once('=') {
            Some((k, v)) => (k, true, v),
            None => (o.as_str(), false, ""),
        };
        let key = key.to_lowercase();
        if o.starts_with('@') || (key == "id" && eq) {
            let name = if let Some(n) = o.strip_prefix('@') { n } else { value };
            if !ID.is_match(name) {
                return Err(format!("bad id {}: 1-24 letters, digits, - or _", py_repr(o)));
            }
            out.insert("id".into(), json!(name));
        } else if key == "keep" && !eq {
            out.insert("keep".into(), json!(true));
        } else if key == "straight" && !eq && verb == "arrow" {
            out.insert("straight".into(), json!(true));
        } else if ((key == "color" || key == "colour") && eq) || (!eq && COLORS.contains(&key.as_str())) {
            let c = if eq { value.to_string() } else { key.clone() };
            if COLORS.contains(&c.to_lowercase().as_str()) {
                out.insert("color".into(), json!(c.to_lowercase()));
            } else if HEX.is_match(&c) {
                if c.len() == 9 && u32::from_str_radix(&c[7..], 16).unwrap_or(0) < MIN_ALPHA {
                    return Err(format!(
                        "color {} is nearly invisible: alpha at least {MIN_ALPHA:02x}",
                        py_repr(&c)
                    ));
                }
                out.insert("color".into(), json!(c.to_lowercase()));
            } else {
                return Err(format!(
                    "unknown color {}: use a name ({}...) or #RRGGBB",
                    py_repr(&c),
                    COLORS[..6].join(", ")
                ));
            }
        } else if key == "icon" && eq && ICONS.contains(&verb) {
            if !ICON.is_match(value) {
                return Err(format!("bad icon {}: an SF Symbol name like star.fill", py_repr(value)));
            }
            if REFUSED_ICONS.contains(&value) {
                return Err(format!(
                    "icon {} is not allowed: a drawing never wears the system's marks",
                    py_repr(value)
                ));
            }
            out.insert("icon".into(), json!(value));
        } else if key == "width" && eq && WIDTHS.contains(&verb) {
            match number(value) {
                Some(w) if (1..=MAX_WIDTH).contains(&w) => {
                    out.insert("width".into(), json!(w));
                }
                _ => return Err(format!("width must be 1-{MAX_WIDTH}")),
            }
        } else if key == "speed" && eq && PACED.contains(&verb) {
            let lower = value.to_lowercase();
            let s = SPEED_PRESETS
                .iter()
                .find(|(n, _)| *n == lower)
                .map(|(_, v)| *v)
                .or_else(|| number(value));
            match s {
                Some(s) if (MIN_SPEED..=MAX_SPEED).contains(&s) => {
                    out.insert("speed".into(), json!(s));
                }
                _ => return Err(format!("speed must be slow, normal, fast or {MIN_SPEED}-{MAX_SPEED}")),
            }
        } else {
            return Err(format!("unknown {verb} option {}", py_repr(o)));
        }
    }
    Ok(out)
}

/// One draw line, or None for prose ("Label the field", "Step 1: open it").
pub fn parse(
    verb: &str,
    verb_word: &str,
    rest: &str,
    raw: &str,
    index: usize,
    bounds: Bounds,
    elements: Option<&dyn Elements>,
) -> Option<Parsed> {
    let prose_ok = verb_word.starts_with(|c: char| c.is_uppercase());
    let bad = |reason: String| {
        if prose_ok {
            None
        } else {
            Some(Parsed::Rejected(Rejected {
                raw: raw.into(),
                reason,
                index,
            }))
        }
    };
    if verb == "clear" {
        if !rest.is_empty() {
            return None;
        }
        let mut c = Command::new("clear", Map::new(), "clear", index);
        c.source = (raw != "clear").then(|| raw.to_string());
        return Some(Parsed::Command(c));
    }
    let mut toks = match tokens(rest) {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    if verb == "answer" && toks.first().is_some_and(|t| t.starts_with(':')) {
        toks[0].remove(0);
        if toks[0].is_empty() {
            toks.remove(0);
        }
    }
    let first = toks.first().cloned().unwrap_or_default();
    let mut starts = !first.is_empty()
        && (number(&first).is_some()
            || ELEM.is_match(&first)
            || quoted(&first)
            || (verb == "erase" && first.starts_with('@')));
    if verb == "answer" && !toks.is_empty() && !starts && !prose_ok {
        // `answer The menu is at the top` (lowercase verb): the rest is the text.
        let body = py_strip(rest.trim_start_matches(':')).replace('"', "\\\"");
        toks = vec![format!("\"{body}\"")];
        starts = true;
    }
    if !starts {
        return None;
    }
    let mut args = Map::new();
    let mut i = 0;
    let mut element = None;
    let mut nums: Vec<i64> = Vec::new();
    if verb == "step" {
        let Some(k) = number(&first) else {
            return bad(needs("step").into());
        };
        if !(1..=MAX_STEP).contains(&k) {
            return bad(format!("step number must be 1-{MAX_STEP}"));
        }
        args.insert("n".into(), json!(k));
        i = 1;
    }
    if let Some(m) = toks.get(i).and_then(|t| ELEM.captures(t)) {
        if !ELEMENT_SHAPES.contains(&verb) {
            return bad(format!("{verb} takes coordinates, not #N"));
        }
        element = Some(super::text::int(&m[1]).unwrap_or(0));
        i += 1;
    } else {
        while let Some(v) = toks.get(i).and_then(|t| number(t)) {
            nums.push(v);
            i += 1;
        }
    }
    let mut text = None;
    if toks.get(i).is_some_and(|t| quoted(t)) {
        match text_arg(&toks[i], verb) {
            Ok(t) => text = Some(t),
            Err(e) => return bad(e),
        }
        if !LABELED.contains(&verb) && !NEEDS_TEXT.contains(&verb) {
            return bad(format!("{verb} takes no text"));
        }
        i += 1;
    }
    let opts = match options(verb, &toks[i.min(toks.len())..]) {
        Ok(o) => o,
        Err(e) => return bad(e),
    };
    if NEEDS_TEXT.contains(&verb) && text.is_none() {
        return bad(needs(verb).into());
    }
    let size = match (bounds.width, bounds.height) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };
    let inside = |x: i64, y: i64| bounds.inside(x, y);
    let kind;
    if let Some(n) = element {
        let Some(elements) = elements else {
            return bad("no element table this turn; use coordinates".into());
        };
        let Some(el) = elements.get(n) else {
            return bad(format!("no element #{n} in the table"));
        };
        args.insert("el".into(), json!(n));
        args.insert("element".into(), Value::Object(el.clone()));
        args.insert("table".into(), elements.table());
        kind = format!("el_{verb}");
    } else {
        kind = verb.to_string();
        let n = nums.len();
        if let Some(c) = num_count(verb) {
            if n != c {
                return bad(needs(verb).into());
            }
        } else if verb == "step" {
            if n != 2 {
                return bad(needs("step").into());
            }
        } else if verb == "stroke" {
            if !n.is_multiple_of(2) || !(4..=2 * MAX_STROKE_POINTS).contains(&n) {
                return bad(needs("stroke").into());
            }
        } else if verb == "pen" || verb == "marker" {
            if !n.is_multiple_of(2) || !(4..=2 + 2 * MAX_INK_MOVES).contains(&n) {
                return bad(format!("{verb} needs X Y then 1-{MAX_INK_MOVES} moves DX DY"));
            }
        } else if verb == "erase" {
            let only_id = n == 0 && opts.contains_key("id") && opts.len() == 1;
            if !only_id && (n != 4 || !opts.is_empty()) {
                return bad(needs("erase").into());
            }
        } else if verb == "answer" && n != 0 && n != 2 {
            return bad(needs("answer").into());
        }
        if matches!(verb, "box" | "highlight" | "ellipse") || (verb == "erase" && n == 4) {
            let (x, y, bw, bh) = (nums[0], nums[1], nums[2], nums[3]);
            if !inside(x, y) {
                return bad(format!("{verb} corner {x},{y} outside screenshot"));
            }
            if bw <= 0 || bh <= 0 {
                return bad(format!("{verb} needs positive W H"));
            }
            if let Some((w, h)) = size
                && (x + bw > w || y + bh > h)
            {
                return bad(format!("{verb} {x},{y} {bw}x{bh} runs outside screenshot"));
            }
            args.insert("x".into(), json!(x));
            args.insert("y".into(), json!(y));
            args.insert("w".into(), json!(bw));
            args.insert("h".into(), json!(bh));
        } else if verb == "circle" {
            let (x, y, r) = (nums[0], nums[1], nums[2]);
            if !inside(x, y) {
                return bad(format!("circle centre {x},{y} outside screenshot"));
            }
            if r <= 0 {
                return bad("circle needs a positive R".into());
            }
            if let Some((w, h)) = size
                && r > w.max(h)
            {
                return bad("circle R larger than the screenshot".into());
            }
            args.insert("x".into(), json!(x));
            args.insert("y".into(), json!(y));
            args.insert("r".into(), json!(r));
        } else if verb == "line" || verb == "arrow" {
            let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
            if !(inside(x1, y1) && inside(x2, y2)) {
                return bad(format!("{verb} point outside screenshot"));
            }
            if (x1, y1) == (x2, y2) {
                return bad(format!("{verb} needs two different points"));
            }
            for (k, v) in [("x1", x1), ("y1", y1), ("x2", x2), ("y2", y2)] {
                args.insert(k.into(), json!(v));
            }
        } else if verb == "stroke" {
            let pts: Vec<[i64; 2]> = nums.chunks(2).map(|p| [p[0], p[1]]).collect();
            if !pts.iter().all(|p| inside(p[0], p[1])) {
                return bad("stroke point outside screenshot".into());
            }
            args.insert("pts".into(), json!(pts));
        } else if verb == "pen" || verb == "marker" {
            let (x, y) = (nums[0], nums[1]);
            let moves: Vec<[i64; 2]> = nums[2..].chunks(2).map(|p| [p[0], p[1]]).collect();
            if !inside(x, y) {
                return bad(format!("{verb} start {x},{y} outside screenshot"));
            }
            let (mut cx, mut cy) = (x, y);
            for m in &moves {
                cx += m[0];
                cy += m[1];
                if !inside(cx, cy) {
                    return bad(format!("{verb} runs outside screenshot at {cx},{cy}"));
                }
            }
            args.insert("x".into(), json!(x));
            args.insert("y".into(), json!(y));
            args.insert("moves".into(), json!(moves));
        } else if n == 2 {
            let (x, y) = (nums[0], nums[1]);
            if !inside(x, y) {
                return bad(format!("{verb} {x},{y} outside screenshot"));
            }
            args.insert("x".into(), json!(x));
            args.insert("y".into(), json!(y));
        }
    }
    if let Some(t) = text {
        args.insert(
            if NEEDS_TEXT.contains(&verb) { "text" } else { "label" }.into(),
            json!(t),
        );
    }
    args.extend(opts);
    let mut cmd = Command::new(&kind, args, raw, index);
    cmd.raw = format_line(&cmd);
    if cmd.raw != raw {
        cmd.source = Some(raw.to_string());
    }
    Some(Parsed::Command(cmd))
}

pub fn base_verb(verb: &str) -> &str {
    if ELEMENT_DRAW_VERBS.contains(&verb) {
        &verb[3..]
    } else {
        verb
    }
}

fn ints(a: &Map<String, Value>, k: &str) -> String {
    a.get(k).and_then(Value::as_i64).unwrap_or(0).to_string()
}

fn pairs(v: Option<&Value>) -> Vec<[i64; 2]> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    Some([p.first()?.as_i64()?, p.get(1)?.as_i64()?])
                })
                .collect()
        })
        .unwrap_or_default()
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

/// Canonical text of a draw line (what the client parses).
pub fn format_line(cmd: &Command) -> String {
    let a = &cmd.args;
    let verb = base_verb(&cmd.verb);
    let mut parts = vec![verb.to_string()];
    if verb == "step" {
        parts.push(ints(a, "n"));
    }
    let keys = |ks: &[&str]| ks.iter().map(|k| ints(a, k)).collect::<Vec<_>>();
    if let Some(el) = a.get("el") {
        parts.push(format!("#{}", el.as_i64().unwrap_or(0)));
    } else if matches!(verb, "box" | "highlight" | "ellipse" | "erase") && a.contains_key("w") {
        parts.extend(keys(&["x", "y", "w", "h"]));
    } else if verb == "circle" {
        parts.extend(keys(&["x", "y", "r"]));
    } else if verb == "line" || verb == "arrow" {
        parts.extend(keys(&["x1", "y1", "x2", "y2"]));
    } else if verb == "stroke" {
        parts.extend(pairs(a.get("pts")).iter().flatten().map(i64::to_string));
    } else if verb == "pen" || verb == "marker" {
        parts.extend(keys(&["x", "y"]));
        parts.extend(pairs(a.get("moves")).iter().flatten().map(i64::to_string));
    } else if a.contains_key("x") {
        parts.extend(keys(&["x", "y"]));
    }
    for key in ["label", "text"] {
        if let Some(Value::String(s)) = a.get(key)
            && !s.is_empty()
        {
            parts.push(quote(s));
        }
    }
    if let Some(id) = a.get("id").and_then(Value::as_str) {
        parts.push(format!("@{id}"));
    }
    if let Some(c) = a.get("color").and_then(Value::as_str) {
        parts.push(format!("color={c}"));
    }
    if let Some(c) = a.get("icon").and_then(Value::as_str) {
        parts.push(format!("icon={c}"));
    }
    if a.contains_key("width") {
        parts.push(format!("width={}", ints(a, "width")));
    }
    if a.contains_key("speed") {
        parts.push(format!("speed={}", ints(a, "speed")));
    }
    if truthy(a.get("straight")) {
        parts.push("straight".into());
    }
    if truthy(a.get("keep")) {
        parts.push("keep".into());
    }
    parts.join(" ")
}

/// A draw line written on the 0-1000 grid, in frame pixels. Places are
/// scaled like clicks, sizes like inspect and a radius by the mean side.
/// Lines whose endpoints, or ink whose whole path, collapse to one pixel are
/// rejected.
pub fn to_frame(cmd: Command, width: i64, height: i64) -> Parsed {
    if !DRAW_VERBS.contains(&cmd.verb.as_str()) {
        return Parsed::Command(cmd); // element shapes carry no coordinates
    }
    let reject = |reason: String| {
        Parsed::Rejected(Rejected {
            raw: cmd.as_written().to_string(),
            reason,
            index: cmd.index,
        })
    };
    let mut a = cmd.args.clone();
    let geti = |m: &Map<String, Value>, k: &str| m.get(k).and_then(Value::as_i64).unwrap_or(0);
    for (kx, ky) in [("x", "y"), ("x1", "y1"), ("x2", "y2")] {
        if a.contains_key(kx) {
            let (x, y) = (grid_to_px(geti(&a, kx), width), grid_to_px(geti(&a, ky), height));
            a.insert(kx.into(), json!(x));
            a.insert(ky.into(), json!(y));
        }
    }
    if (cmd.verb == "line" || cmd.verb == "arrow")
        && (geti(&a, "x1"), geti(&a, "y1")) == (geti(&a, "x2"), geti(&a, "y2"))
    {
        return reject(format!("{} needs two different points in pixels", cmd.verb));
    }
    if a.contains_key("w") {
        // The grid includes 1000. A rounded extent can reach past the last pixel.
        let w = grid_len_to_px(geti(&a, "w"), width).min(width - geti(&a, "x"));
        let h = grid_len_to_px(geti(&a, "h"), height).min(height - geti(&a, "y"));
        a.insert("w".into(), json!(w));
        a.insert("h".into(), json!(h));
    }
    if a.contains_key("r") {
        let r = grid_len_to_px(geti(&a, "r"), mean_side(width, height));
        a.insert("r".into(), json!(r));
    }
    if a.contains_key("pts") {
        let pts: Vec<[i64; 2]> = pairs(a.get("pts"))
            .iter()
            .map(|p| [grid_to_px(p[0], width), grid_to_px(p[1], height)])
            .collect();
        a.insert("pts".into(), json!(pts));
    }
    if a.contains_key("moves") {
        // Scale each endpoint before taking differences: rounding single
        // steps loses small moves and lets the path drift outside the frame.
        let (mut gx, mut gy) = (cmd.int("x"), cmd.int("y"));
        let (mut x, mut y) = (geti(&a, "x"), geti(&a, "y"));
        let mut moves = Vec::new();
        for m in pairs(a.get("moves")) {
            gx += m[0];
            gy += m[1];
            let (nx, ny) = (grid_to_px(gx, width), grid_to_px(gy, height));
            moves.push([nx - x, ny - y]);
            (x, y) = (nx, ny);
        }
        if !moves.iter().any(|m| m[0] != 0 || m[1] != 0) {
            return reject(format!("{} needs a path longer than one pixel", cmd.verb));
        }
        a.insert("moves".into(), json!(moves));
    }
    let source = cmd.source.clone().unwrap_or_else(|| cmd.raw.clone());
    let mut out = Command {
        verb: cmd.verb.clone(),
        args: a,
        raw: cmd.raw.clone(),
        index: cmd.index,
        source: Some(source),
    };
    out.raw = format_line(&out);
    Parsed::Command(out)
}

/// True for the four v1 ink lines with nothing new on them.
pub fn is_legacy(cmd: &Command) -> bool {
    LEGACY_KEYS
        .iter()
        .find(|(v, _)| *v == cmd.verb)
        .is_some_and(|(_, keys)| cmd.args.keys().all(|k| keys.contains(&k.as_str())))
}

/// The words a draw line shows (labels, cards, answers), for history and logs.
pub fn text_of(cmd: &Command) -> String {
    for k in ["text", "label"] {
        if let Some(Value::String(s)) = cmd.args.get(k)
            && !s.is_empty()
        {
            return s.clone();
        }
    }
    String::new()
}

// ------------------------------------------------------------------ limits

/// What the brain lets a model draw before any line reaches the client.
#[derive(Clone, Debug)]
pub struct DrawBudget {
    pub per_turn: usize,
    pub per_window: usize,
    pub window_s: f64,
    pub max_kept: usize,
    pub answers_per_turn: usize,
    times: Vec<f64>,
    turn_count: usize,
    turn_answers: usize,
    kept: BTreeSet<String>,
    kept_anonymous: usize,
}

impl Default for DrawBudget {
    fn default() -> Self {
        Self {
            per_turn: 12,
            per_window: 24,
            window_s: 10.0,
            max_kept: 8,
            answers_per_turn: 2,
            times: vec![],
            turn_count: 0,
            turn_answers: 0,
            kept: BTreeSet::new(),
            kept_anonymous: 0,
        }
    }
}

impl DrawBudget {
    pub fn new_turn(&mut self) {
        self.turn_count = 0;
        self.turn_answers = 0;
    }

    /// None when the line may go out (and it is counted), else why not.
    pub fn check(&mut self, cmd: &Command, now: f64) -> Option<String> {
        let verb = base_verb(&cmd.verb);
        let id = cmd.args.get("id").and_then(Value::as_str).filter(|s| !s.is_empty());
        if verb == "clear" {
            self.cleared();
            return None;
        }
        if verb == "erase" {
            if let Some(id) = cmd.args.get("id").and_then(Value::as_str) {
                self.kept.remove(id);
            }
            return None;
        }
        self.times.retain(|t| now - t < self.window_s);
        if self.turn_count >= self.per_turn {
            return Some(format!(
                "too many drawings this turn (at most {}); clear or erase first",
                self.per_turn
            ));
        }
        if self.times.len() >= self.per_window {
            return Some(format!(
                "drawing too fast (at most {} in {:.0} s)",
                self.per_window, self.window_s
            ));
        }
        if verb == "answer" && self.turn_answers >= self.answers_per_turn {
            return Some(format!("at most {} answer cards per turn", self.answers_per_turn));
        }
        if truthy(cmd.args.get("keep")) {
            let name = cmd.args.get("id").and_then(Value::as_str);
            let known = name.is_some_and(|n| self.kept.contains(n));
            if !known && self.kept.len() + self.kept_anonymous >= self.max_kept {
                return Some(format!("at most {} kept drawings; erase or clear first", self.max_kept));
            }
            match id {
                Some(n) => {
                    self.kept.insert(n.to_string());
                }
                None => self.kept_anonymous += 1,
            }
        } else if let Some(n) = id {
            self.kept.remove(n); // redrawn without keep: it fades now
        }
        self.turn_count += 1;
        self.turn_answers += usize::from(verb == "answer");
        self.times.push(now);
        None
    }

    /// The user wiped the drawings: nothing is kept any more.
    pub fn cleared(&mut self) {
        self.kept.clear();
        self.kept_anonymous = 0;
    }

    /// A kept line counted by `check` never stayed on screen: free its slot.
    pub fn release(&mut self, cmd: &Command) {
        if !truthy(cmd.args.get("keep")) || matches!(base_verb(&cmd.verb), "clear" | "erase") {
            return;
        }
        match cmd.args.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            Some(id) => {
                self.kept.remove(id);
            }
            None => self.kept_anonymous = self.kept_anonymous.saturating_sub(1),
        }
    }

    /// The user dismissed drawings: named ones free their slot; an unnamed
    /// one frees one unnamed slot.
    pub fn dismissed(&mut self, ids: &[String]) {
        if ids.is_empty() {
            self.kept_anonymous = self.kept_anonymous.saturating_sub(1);
        } else {
            for i in ids {
                self.kept.remove(i);
            }
        }
    }
}

/// A drawing id a client may name (`@id`).
pub fn valid_id(s: &str) -> bool {
    ID.is_match(s)
}

/// What the client reports back (`draw.event`).
pub const EVENT_KINDS: &[&str] = &["cleared", "dismissed", "moved", "paused", "resumed"];

/// One planner feedback line for a `draw.event` from the client.
pub fn feedback_line(kind: &str, ids: &[String], by: &str) -> String {
    let names = if ids.is_empty() {
        "a drawing".to_string()
    } else {
        ids.iter().map(|i| format!("@{i}")).collect::<Vec<_>>().join(", ")
    };
    match kind {
        "cleared" if by == "user" => "The user cleared your drawings. Do not draw them again unless asked.".into(),
        "cleared" => "Your drawings were cleared.".into(),
        "dismissed" => format!("The user dismissed {names}. Do not draw it again unless asked."),
        "moved" => format!("{names} moved with its window or element: the screen changed, look again before clicking."),
        "paused" => {
            "The user paused drawing: draw lines are not shown until they turn it back on. Answer with say.".into()
        }
        "resumed" => "Drawing is back on.".into(),
        _ => format!("drawing event {kind}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: &str) -> Option<Parsed> {
        super::super::parse_line(
            line,
            Bounds {
                width: Some(800),
                height: Some(600),
            },
            0,
            None,
            super::super::keys::KeyHost { windows: false },
        )
    }

    fn raw(line: &str) -> String {
        match p(line) {
            Some(Parsed::Command(c)) => c.raw,
            Some(Parsed::Rejected(r)) => format!("REJ {}", r.reason),
            None => "NONE".into(),
        }
    }

    #[test]
    fn canonical_lines() {
        assert_eq!(
            raw("box 10, 20, 30, 40 \"Save\" red keep"),
            "box 10 20 30 40 \"Save\" color=red keep"
        );
        assert_eq!(raw("step 2 100 100 icon=star.fill"), "step 2 100 100 icon=star.fill");
        assert_eq!(raw("answer The menu is up top"), "answer \"The menu is up top\"");
        assert_eq!(raw("erase @a"), "erase @a");
        assert_eq!(raw("ink clear"), "clear");
        assert_eq!(raw("Label the field"), "NONE");
        assert_eq!(
            raw("label 1 2 \"Type your password here\""),
            "REJ label text asks for a password or code: Freefall never asks for one on screen"
        );
        assert_eq!(
            raw("box 1 2 3 4 color=#ff000010"),
            "REJ color '#ff000010' is nearly invisible: alpha at least 40"
        );
        assert_eq!(raw("card 1 2 \"see [docs](https://x.y)\""), "card 1 2 \"see docs\"");
    }

    #[test]
    fn budget_limits_kept() {
        let mut b = DrawBudget {
            max_kept: 1,
            ..Default::default()
        };
        let mut c = Command::new("box", Map::new(), "box", 0);
        c.args.insert("keep".into(), json!(true));
        assert!(b.check(&c, 0.0).is_none());
        assert!(b.check(&c, 0.1).is_some());
        b.release(&c);
        assert!(b.check(&c, 0.2).is_none());
    }
}
