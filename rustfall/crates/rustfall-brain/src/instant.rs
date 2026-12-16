//! Instant commands: a small English grammar matched before any model call
//! (`src/freefall/instant.py`).
//!
//! ```text
//! open <app or folder>       -> open "<name>"
//! scroll up|down [N]         -> scroll X Y 0 DY   (N notches of 3 lines, default 3)
//! scroll down a [full] page | page down | scroll up 2 pages | half a page
//!                            -> scroll X Y 0 DY   (a page is 85% of the frame height)
//! next tab | previous tab    -> press control+tab | press control+shift+tab
//! zoom in | zoom out         -> press cmd+= | press cmd+-   (ctrl on Windows and Linux)
//! find | go back | go forward | reload | new tab | undo (and Spanish)
//!                            -> one key chord
//! press <key chord>          -> press <chord>
//! click | double click | right click   -> at the pointer
//! type <text>                -> type "<text>"
//! again | a little more      -> within 15 s of a scroll: the same scroll
//! another page | one more page -> the same scroll again within 15 s, else one page down
//! ```
//!
//! A match becomes ordinary command lines, which run through the safety gate
//! and the session's mode exactly like lines a model wrote. Anything else,
//! including a phrase that only looks like one of these ("open the settings
//! and turn on dark mode"), returns None and goes to the model.

use std::sync::LazyLock;

use rustfall_llm::pyre::{I, NONE, PyRegex};

use crate::commands::keys::{KeyHost, parse_combo};
use crate::commands::links::{instant_link, link_error};
use crate::commands::text::{clen, int, printable, py_strip, quote};
use crate::commands::{MAX_OPEN_CHARS as MAX_LINK_CHARS, MAX_TYPE_CHARS};
use crate::prompt::Platform;

pub const REPEAT_WINDOW_S: f64 = 15.0;
/// One scroll notch: 3 lines of 40 px in screenshot space.
pub const NOTCH_PX: i64 = 120;
pub const DEFAULT_NOTCHES: i64 = 3;
pub const MAX_NOTCHES: i64 = 30;
pub const MAX_OPEN_CHARS: usize = 60;
/// A page: this much of the frame height, so a little context stays.
pub const PAGE_FRACTION: f64 = 0.85;
pub const MAX_PAGES: i64 = 10;

fn re(p: &str) -> PyRegex {
    PyRegex::new(p, I)
}

/// Words that make a phrase a task for the model rather than an instant command.
static TASKY: LazyLock<PyRegex> = LazyLock::new(|| {
    re(r"\b(and|then|in|into|on|onto|to|with|for|from|at|about|after|before|until|so|that|which|if)\b|[,;:!?]")
});
static ARTICLE: LazyLock<PyRegex> = LazyLock::new(|| re(r"^(a|an|the|my|some|this|that|new)\b"));
static OPEN_NAME: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(r"^[\w .'&+~/-]+$", NONE));
static POLITE: LazyLock<PyRegex> =
    LazyLock::new(|| re(r"^(?:please\s+|hey\s+freefall[,\s]+|freefall[,\s]+|can you\s+|could you\s+)+"));
static PLEASE: LazyLock<PyRegex> = LazyLock::new(|| re(r",?\s+please[.!]*$"));
static OPEN_ANY: LazyLock<PyRegex> = LazyLock::new(|| re(r"^open\s+(.+)$"));
static SCROLL: LazyLock<PyRegex> = LazyLock::new(|| {
    re(
        r"^scroll\s+(up|down)(?:\s+(?:by\s+)?(\d{1,3})(?:\s+(?:times|notches|steps|lines))?|\s+(a\s+(?:little\s+)?bit|a\s+little|a\s+lot|more))?$",
    )
});
static PAGE_SCROLL: LazyLock<PyRegex> = LazyLock::new(|| {
    re(concat!(
        r"^(?:scroll|go|move)\s+(up|down)\s+(?:by\s+)?",
        r"(?:(half)\s+(?:a\s+|of\s+a\s+)?|(a|one|two|three|four|five|\d{1,2})\s+(?:full\s+|whole\s+|entire\s+)?)",
        r"(?:page|screen)s?$"
    ))
});
static PAGE_KEY: LazyLock<PyRegex> = LazyLock::new(|| re(r"^page\s+(up|down)$"));
static ANOTHER_PAGE: LazyLock<PyRegex> =
    LazyLock::new(|| re(r"^(?:another|one\s+more|next)\s+(?:full\s+)?(?:page|screen)$|^another(?:\s+one)?$"));
static TAB: LazyLock<PyRegex> =
    LazyLock::new(|| re(r"^(?:(?:go|switch)\s+to\s+)?(?:the\s+)?(next|previous|prev)\s+tab$"));
static ZOOM: LazyLock<PyRegex> = LazyLock::new(|| re(r"^zoom\s+(in|out)$"));
static CLICK: LazyLock<PyRegex> =
    LazyLock::new(|| re(r"^(?:(double|right)[\s-]?)?click(?:\s+(?:here|there|it|that))?$"));
static THE: LazyLock<PyRegex> = LazyLock::new(|| re(r"^(the|my)\s+"));
static APP: LazyLock<PyRegex> = LazyLock::new(|| re(r"\s+(app|application)$"));
static FOLDER: LazyLock<PyRegex> = LazyLock::new(|| re(r"\s+folder$"));
static CHORD_THE: LazyLock<PyRegex> = LazyLock::new(|| re(r"^(the\s+)"));
static CHORD_KEY: LazyLock<PyRegex> = LazyLock::new(|| re(r"\s+(key|keys)$"));

/// Common app shortcuts, English and Spanish, by exact phrasing only:
/// anything longer ("find Jev on this page") goes to the model. Each is one
/// key chord, so nothing is typed and no text field is involved.
const SHORTCUT_PHRASES: &[(&str, &str)] = &[
    (
        "find",
        concat!(
            r"find|find\s+(?:on|in)\s+(?:this\s+|the\s+)?page|(?:open|show)\s+(?:the\s+)?find(?:\s+bar)?",
            r"|search\s+(?:on\s+)?(?:this|the)\s+page",
            r"|abr[ea]\s+(?:la\s+)?barra\s+de\s+b[uú]squeda|buscar\s+en\s+(?:la|esta)\s+p[aá]gina"
        ),
    ),
    (
        "back",
        r"(?:go\s+)?back|go\s+back\s+a\s+page|(?:ir\s+)?atr[aá]s|vuelve\s+atr[aá]s|volver(?:\s+atr[aá]s)?|regresar",
    ),
    // A bare "forward" could mean an email.
    ("forward", r"go\s+forward|(?:ir\s+)?adelante|avanzar"),
    (
        "reload",
        concat!(
            r"(?:reload|refresh)(?:\s+(?:the|this)\s+page)?",
            r"|(?:recarga|recargar|actualiza|actualizar)(?:\s+(?:la|esta)\s+p[aá]gina)?"
        ),
    ),
    (
        "new_tab",
        r"(?:open\s+)?(?:a\s+)?new\s+tab|(?:abr[ea]\s+)?(?:una\s+)?nueva\s+pesta[nñ]a",
    ),
    ("undo", r"undo(?:\s+(?:that|it|this))?|deshac(?:er|e)(?:\s+eso)?"),
];

static SHORTCUTS: LazyLock<Vec<(&'static str, PyRegex)>> = LazyLock::new(|| {
    SHORTCUT_PHRASES
        .iter()
        .map(|(name, rx)| (*name, re(&format!("^(?:{rx})$"))))
        .collect()
});

static REPEAT: LazyLock<PyRegex> = LazyLock::new(|| {
    re(concat!(
        r"^(?:(again|once\s+more|one\s+more\s+time|keep\s+going|keep\s+scrolling|scroll\s+more|more)",
        r"|((?:a\s+)?(?:little|tiny|bit|wee)(?:\s+bit)?\s+more))$"
    ))
});

fn shortcut_keys(name: &str, platform: Platform) -> Vec<String> {
    let mac = platform == Platform::Macos;
    let keys: [&str; 2] = match name {
        "back" if mac => ["cmd", "["],
        "back" => ["alt", "left"],
        "forward" if mac => ["cmd", "]"],
        "forward" => ["alt", "right"],
        _ => {
            let key = match name {
                "find" => "f",
                "reload" => "r",
                "new_tab" => "t",
                _ => "z",
            };
            [if mac { "cmd" } else { "control" }, key]
        }
    };
    keys.map(String::from).to_vec()
}

/// A matched command that cannot run here; the message is for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstantError(pub String);

impl std::fmt::Display for InstantError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InstantError {}

#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    /// open | scroll | press | click | type | repeat
    pub kind: &'static str,
    /// open: the name; type: the text.
    pub text: String,
    pub keys: Vec<String>,
    pub dx: i64,
    pub dy: i64,
    pub button: &'static str,
    pub count: u32,
    /// repeat: 1 = again, 0.5 = a little more.
    pub scale: f64,
    /// scroll: signed pages (down > 0); [`plan`] turns it into pixels of the frame.
    pub pages: f64,
}

impl Intent {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            text: String::new(),
            keys: vec![],
            dx: 0,
            dy: 0,
            button: "left",
            count: 1,
            scale: 1.0,
            pages: 0.0,
        }
    }

    fn with_text(kind: &'static str, text: &str) -> Self {
        Self {
            text: text.into(),
            ..Self::new(kind)
        }
    }

    fn press(keys: Vec<String>) -> Self {
        Self {
            keys,
            ..Self::new("press")
        }
    }

    fn scroll_pages(pages: f64) -> Self {
        Self {
            pages,
            ..Self::new("scroll")
        }
    }

    fn repeat(dx: i64, dy: i64, scale: f64) -> Self {
        Self {
            dx,
            dy,
            scale,
            ..Self::new("repeat")
        }
    }
}

/// Python's `str.isspace` for one character.
fn py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// Python's `str.split()`.
fn py_split(s: &str) -> Vec<&str> {
    s.split(py_space).filter(|w| !w.is_empty()).collect()
}

fn quoted(s: &str) -> Option<String> {
    let s = py_strip(s);
    let cs: Vec<char> = s.chars().collect();
    if cs.len() >= 2 {
        let (first, last) = (cs[0], cs[cs.len() - 1]);
        if (first == last && matches!(first, '"' | '\'' | '“')) || (first == '“' && last == '”') {
            return Some(cs[1..cs.len() - 1].iter().collect());
        }
    }
    None
}

/// The groups of a match at the start of `text`, or None.
fn groups(rx: &PyRegex, text: &str) -> Option<Vec<Option<String>>> {
    let caps = rx.inner().captures(text).ok()??;
    if caps.get(0)?.start() != 0 {
        return None;
    }
    Some(
        (0..caps.len())
            .map(|i| caps.get(i).map(|m| m.as_str().to_string()))
            .collect(),
    )
}

fn within_window(last_scroll: Option<(f64, i64, i64)>, now: Option<f64>) -> Option<(i64, i64)> {
    let ((t, dx, dy), now) = (last_scroll?, now?);
    (0.0 <= now - t && now - t <= REPEAT_WINDOW_S && (dx != 0 || dy != 0)).then_some((dx, dy))
}

/// The instant command `text` asks for, or None (send it to the model).
///
/// `last_scroll` is (time, dx, dy) of the last scroll that ran in this
/// session; "again" and "a little more" match only within 15 s of it.
/// `platform` is the client's: zoom and the shortcuts use ctrl off macOS.
pub fn match_text(
    text: &str,
    last_scroll: Option<(f64, i64, i64)>,
    now: Option<f64>,
    platform: Platform,
    host: KeyHost,
) -> Option<Intent> {
    if py_strip(text).contains('\n') || clen(text) > MAX_TYPE_CHARS + 16 {
        return None;
    }
    // Before stripping sentence punctuation: a final dot or ! may belong to
    // the address. Keep multi-part requests on the planner path.
    let request = POLITE.sub(py_strip(text), "").into_owned();
    let request = PLEASE.sub(&request, "").into_owned();
    if let Some(g) = groups(&OPEN_ANY, &request) {
        let rest = g[1].clone().unwrap_or_default();
        let q = quoted(&rest);
        if q.is_some() || !rest.chars().any(py_space) {
            let name = q.filter(|q| !q.is_empty()).unwrap_or(rest);
            if let Some(link) = instant_link(&name) {
                return Some(Intent::with_text("open", &link));
            }
        }
    }
    let replaced = request.replace('’', "'");
    let s = py_strip(replaced.trim_end_matches([' ', '.', '!']));
    if s.is_empty() {
        return None;
    }
    let low = s.to_lowercase();
    let (verb, rest) = s.split_once(' ').unwrap_or((s, ""));
    let verb = verb.to_lowercase();
    let rest = py_strip(rest);

    // Quoted words are text to act on, never a shortcut ("search 'undo'").
    if !s.chars().any(|c| "\"'“”‘«»".contains(c)) {
        let phrase = py_strip(low.trim_start_matches(['¡', '¿']));
        // The first alternative that matches, as in Python's one big pattern.
        if let Some((name, _)) = SHORTCUTS.iter().find(|(_, rx)| groups(rx, phrase).is_some()) {
            return Some(Intent::press(shortcut_keys(name, platform)));
        }
    }

    if verb == "type" && !rest.is_empty() {
        let body = match quoted(rest) {
            Some(q) => q,
            None => {
                // Unquoted: literal text only when it does not read like a
                // task ("type a reply to Anna" goes to the model).
                if ARTICLE.matches_at_start(rest) || TASKY.search(rest) {
                    return None;
                }
                rest.to_string()
            }
        };
        if body.is_empty() || clen(&body) > MAX_TYPE_CHARS || body.contains('\n') || !printable(&body) {
            return None;
        }
        return Some(Intent::with_text("type", &body));
    }

    if verb == "open" && !rest.is_empty() {
        let name = THE.sub(rest, "").into_owned();
        let name = APP.sub(py_strip(&name), "").into_owned();
        let name = FOLDER.sub(py_strip(&name), "").into_owned();
        let name = py_strip(&name);
        let lower = name.to_lowercase();
        if name.is_empty()
            || clen(name) > MAX_OPEN_CHARS
            || py_split(name).len() > 4
            || !OPEN_NAME.matches_at_start(name)
            || ARTICLE.matches_at_start(name)
            || TASKY.search(name)
            || ["tab", "window", "it", "this", "that", "up", "a new tab", "new tab"].contains(&lower.as_str())
        {
            return None;
        }
        return Some(Intent::with_text("open", name));
    }

    if let Some(g) = groups(&SCROLL, &low) {
        let sign = if g[1].as_deref() == Some("down") { 1 } else { -1 };
        let mut notches = DEFAULT_NOTCHES;
        if let Some(n) = &g[2] {
            notches = int(n)?;
            if !(1..=MAX_NOTCHES).contains(&notches) {
                return None;
            }
        } else if let Some(word) = &g[3] {
            notches = if word.contains("lot") {
                8
            } else if word == "more" {
                DEFAULT_NOTCHES
            } else {
                1
            };
        }
        return Some(Intent {
            dy: sign * notches * NOTCH_PX,
            ..Intent::new("scroll")
        });
    }

    if let Some(g) = groups(&PAGE_SCROLL, &low) {
        let sign = if g[1].as_deref() == Some("down") { 1.0 } else { -1.0 };
        if g[2].is_some() {
            return Some(Intent::scroll_pages(sign * 0.5));
        }
        let word = g[3].clone().unwrap_or_default();
        let n = match word.as_str() {
            "a" | "one" => 1,
            "two" => 2,
            "three" => 3,
            "four" => 4,
            "five" => 5,
            w => int(w)?,
        };
        if !(1..=MAX_PAGES).contains(&n) {
            return None;
        }
        return Some(Intent::scroll_pages(sign * n as f64));
    }

    if let Some(g) = groups(&PAGE_KEY, &low) {
        return Some(Intent::scroll_pages(if g[1].as_deref() == Some("down") {
            1.0
        } else {
            -1.0
        }));
    }

    if groups(&ANOTHER_PAGE, &low).is_some() {
        if let Some((dx, dy)) = within_window(last_scroll, now) {
            return Some(Intent::repeat(dx, dy, 1.0));
        }
        if low.starts_with("another") && !low.contains("page") && !low.contains("screen") {
            return None; // a bare "another" means nothing without a scroll just before
        }
        return Some(Intent::scroll_pages(1.0));
    }

    if let Some(g) = groups(&TAB, &low) {
        let keys: &[&str] = if g[1].as_deref() == Some("next") {
            &["control", "tab"]
        } else {
            &["control", "shift", "tab"]
        };
        return Some(Intent::press(keys.iter().map(|k| k.to_string()).collect()));
    }

    if let Some(g) = groups(&ZOOM, &low) {
        let shortcut = if platform == Platform::Macos { "cmd" } else { "control" };
        let key = if g[1].as_deref() == Some("in") { "=" } else { "-" };
        return Some(Intent::press(vec![shortcut.into(), key.into()]));
    }

    if verb == "press" && !rest.is_empty() {
        let chord = CHORD_THE.sub(rest, "").into_owned();
        let chord = CHORD_KEY.sub(&chord, "").into_owned();
        let chord = py_strip(&chord).replace('+', " ");
        let words = py_split(&chord);
        if words.is_empty() || words.len() > 5 {
            return None;
        }
        return Some(Intent::press(parse_combo(&words.join("+"), host)?));
    }

    if let Some(g) = groups(&CLICK, &low) {
        return Some(match g[1].as_deref() {
            Some("double") => Intent {
                count: 2,
                ..Intent::new("click")
            },
            Some("right") => Intent {
                button: "right",
                ..Intent::new("click")
            },
            _ => Intent::new("click"),
        });
    }

    if let Some(g) = groups(&REPEAT, &low)
        && let Some((dx, dy)) = within_window(last_scroll, now)
    {
        return Some(Intent::repeat(dx, dy, if g[2].is_some() { 0.5 } else { 1.0 }));
    }
    None
}

/// Python's `round()` (half to even) as an integer.
fn py_round(v: f64) -> i64 {
    v.round_ties_even() as i64
}

/// `v` times `k`, at least one 40 px line, same direction.
fn scaled(v: i64, k: f64) -> i64 {
    if v == 0 {
        return 0;
    }
    py_round(v.unsigned_abs() as f64 * k).max(40) * v.signum()
}

/// Command lines for `intent` on a frame of `width` x `height` pixels.
///
/// `pointer` is the user's pointer in that frame's pixels, or None when it
/// is unknown or outside the frame. Scrolls land at the pointer when known,
/// else at the frame centre. A click needs the pointer.
pub fn plan(
    intent: &Intent,
    width: i64,
    height: i64,
    pointer: Option<(i64, i64)>,
) -> Result<Vec<String>, InstantError> {
    if width <= 0 || height <= 0 {
        return Err(InstantError("no screen frame yet".into()));
    }
    let pointer = pointer.filter(|&(x, y)| (0..width).contains(&x) && (0..height).contains(&y));
    let (x, y) = pointer.unwrap_or((width.div_euclid(2), height.div_euclid(2)));
    match intent.kind {
        "scroll" => {
            let mut dy = intent.dy;
            if intent.pages != 0.0 {
                let px = py_round(intent.pages.abs() * height as f64 * PAGE_FRACTION).max(NOTCH_PX);
                dy = if intent.pages < 0.0 { -px } else { px };
            }
            Ok(vec![format!("scroll {x} {y} {} {dy}", intent.dx)])
        }
        "repeat" => Ok(vec![format!(
            "scroll {x} {y} {} {}",
            scaled(intent.dx, intent.scale),
            scaled(intent.dy, intent.scale)
        )]),
        "press" => Ok(vec![format!("press {}", intent.keys.join("+"))]),
        "type" => Ok(vec![format!("type {}", quote(&intent.text))]),
        "open" => {
            if let Some(e) = link_error(&intent.text) {
                return Err(InstantError(e.into()));
            }
            if clen(&intent.text) > MAX_LINK_CHARS {
                return Err(InstantError(format!(
                    "open address exceeds {MAX_LINK_CHARS} characters"
                )));
            }
            Ok(vec![format!("open {}", quote(&intent.text))])
        }
        "click" => {
            if pointer.is_none() {
                return Err(InstantError(
                    "Point at what to click, then hold the talk keys and say “click”: the pointer is not over the \
                     screen Freefall sees."
                        .into(),
                ));
            }
            if intent.count == 2 {
                return Ok(vec![format!("double {x} {y}")]);
            }
            let right = if intent.button == "right" { " right" } else { "" };
            Ok(vec![format!("click {x} {y}{right}")])
        }
        k => Err(InstantError(format!("unknown instant command '{k}'"))),
    }
}
