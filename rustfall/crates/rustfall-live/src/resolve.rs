//! Resolve a spoken target ("the search field", "the second result") to a
//! point (live/resolve.py).
//!
//! Order, cheapest first:
//! 1. the accessibility tree from the client (zero model cost, a few ms);
//! 2. a choice question over the numbered tree (the decider, text only);
//! 3. a grounding model on the newest frame (any vision provider spec).
//!
//! The live model never sends raw coordinates it is unsure of: it names the
//! target and this module finds it.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use regex::Regex;
use rustfall_brain::commands::keys::KeyHost;
use rustfall_brain::commands::text::py_repr;
use rustfall_brain::commands::{Bounds, GRID, POINTER, Parsed, grid_to_frame, parse_line};
use rustfall_brain::decide::{DecideInput, Decider, Kind, Question};
use rustfall_brain::elements::{ElementStore, ElementTable};
use rustfall_brain::screen::ScreenFrame;
use rustfall_llm::{CoordinateSpace, Message, Provider, Request, StreamEvent};
use serde_json::{Map, Value};

use crate::base::BoxFut;

pub type Element = Map<String, Value>;

const TEXT_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];
const BUTTON_ROLES: &[&str] = &[
    "AXButton",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXCheckBox",
    "AXRadioButton",
    "AXTab",
    "AXMenuItem",
];

fn role_words(word: &str) -> Option<&'static [&'static str]> {
    Some(match word {
        "field" | "box" | "input" | "textbox" | "searchbox" | "bar" => TEXT_ROLES,
        "button" => BUTTON_ROLES,
        "link" => &["AXLink"],
        "checkbox" => &["AXCheckBox"],
        "tab" => &["AXTab", "AXRadioButton"],
        "menu" => &["AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem"],
        _ => return None,
    })
}

fn ordinal(word: &str) -> Option<i64> {
    Some(match word {
        "first" | "1st" => 1,
        "second" | "2nd" => 2,
        "third" | "3rd" => 3,
        "fourth" | "4th" => 4,
        "fifth" | "5th" => 5,
        "sixth" | "6th" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "last" => -1,
        _ => return None,
    })
}

const STOP: &[&str] = &[
    "the", "a", "an", "on", "in", "of", "to", "at", "for", "please", "that", "this", "it", "one", "item", "element",
    "named", "called", "labeled", "with", "list", "page", "screen", "window", "click", "open", "press", "tap",
];

fn interactive(role: &str) -> bool {
    TEXT_ROLES.contains(&role)
        || BUTTON_ROLES.contains(&role)
        || matches!(
            role,
            "AXCell" | "AXRow" | "AXMenuBarItem" | "AXDisclosureTriangle" | "AXImage" | "AXStaticText"
        )
}

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z0-9]+").unwrap());

/// Lowercase ASCII words, a plural "s" dropped ("results" -> "result").
pub fn words(text: &str) -> Vec<String> {
    WORD.find_iter(&text.to_lowercase())
        .map(|m| {
            let w = m.as_str();
            if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
                w[..w.len() - 1].to_string()
            } else {
                w.to_string()
            }
        })
        .collect()
}

/// Python's `str(v)` for the scalar fields of an element.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => {
                let f = n.as_f64().unwrap_or(0.0);
                if f.fract() == 0.0 && f.abs() < 1e16 {
                    format!("{f:.1}")
                } else {
                    f.to_string()
                }
            }
        },
        other => other.to_string(),
    }
}

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(_) => true,
    }
}

fn num(c: &Element, k: &str, default: f64) -> f64 {
    c.get(k).and_then(Value::as_f64).unwrap_or(default)
}

fn role(c: &Element) -> &str {
    c.get("role").and_then(Value::as_str).unwrap_or("")
}

pub fn candidate_text(c: &Element) -> String {
    ["title", "label", "placeholder", "id", "value"]
        .iter()
        .map(|k| {
            if truthy(c.get(*k)) {
                py_str(&c[*k])
            } else {
                String::new()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// "AXButton 'Search'".
pub fn describe(c: &Element) -> String {
    let name = ["title", "label", "placeholder", "id"]
        .iter()
        .find(|k| truthy(c.get(**k)))
        .map_or(String::new(), |k| py_str(&c[*k]));
    format!("{} '{name}'", role(c)).trim().to_string()
}

pub fn score_candidate(target_words: &[String], roles: Option<&[&str]>, c: &Element) -> f64 {
    let cw: Vec<String> = words(&candidate_text(c));
    let mut s = if target_words.is_empty() {
        if roles.is_some() { 0.6 } else { 0.0 }
    } else {
        let hit = target_words
            .iter()
            .filter(|w| {
                cw.contains(w)
                    || cw
                        .iter()
                        .any(|x| x.len() > 2 && (x.starts_with(w.as_str()) || w.starts_with(x.as_str())))
            })
            .count();
        hit as f64 / target_words.len() as f64
    };
    let r = role(c);
    if let Some(roles) = roles {
        s = if roles.contains(&r) { s + 0.3 } else { s * 0.5 };
    }
    if r == "AXStaticText" {
        s *= 0.8;
    } else if !interactive(r) {
        s *= 0.6;
    }
    if num(c, "w", 1.0) <= 0.0 || num(c, "h", 1.0) <= 0.0 {
        s = 0.0;
    }
    s.min(1.0)
}

/// Python's `round(y / 8)`: ties to even.
fn row(c: &Element) -> f64 {
    (num(c, "y", 0.0) / 8.0).round_ties_even()
}

/// Best AX candidate for a description, with ordinals ("second result"):
/// its index in `candidates` and its score.
pub fn match_ax(target: &str, candidates: &[Element], threshold: f64) -> Option<(usize, f64)> {
    let toks = words(target);
    let ord = toks.iter().find_map(|t| ordinal(t));
    let mut roles: Option<Vec<&str>> = None;
    for t in &toks {
        if let Some(r) = role_words(t) {
            let v = roles.get_or_insert_with(Vec::new);
            for x in r {
                if !v.contains(x) {
                    v.push(x);
                }
            }
        }
    }
    let content: Vec<String> = toks
        .iter()
        .filter(|t| !STOP.contains(&t.as_str()) && ordinal(t).is_none() && role_words(t).is_none())
        .cloned()
        .collect();
    let scored: Vec<(f64, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (score_candidate(&content, roles.as_deref(), c), i))
        .filter(|(s, _)| *s > 0.0)
        .collect();
    if scored.is_empty() {
        return None;
    }
    let best = scored.iter().map(|(s, _)| *s).fold(f64::MIN, f64::max);
    if best < threshold {
        return None;
    }
    let Some(ord) = ord else {
        // max by (score, -y): the first of equals wins, as Python's max.
        let mut top = scored[0];
        for &(s, i) in &scored[1..] {
            let (ts, ti) = top;
            let (y, ty) = (num(&candidates[i], "y", 0.0), num(&candidates[ti], "y", 0.0));
            if s > ts || (s == ts && -y > -ty) {
                top = (s, i);
            }
        }
        return Some((top.1, top.0));
    };
    // Ordinals: among good matches, keep the most common role (rows of
    // results rather than the heading that also says "results"), then count
    // in reading order.
    let group: Vec<usize> = scored
        .iter()
        .filter(|(s, _)| *s >= best - 0.15)
        .map(|(_, i)| *i)
        .collect();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for &i in &group {
        let r = role(&candidates[i]);
        match counts.iter_mut().find(|(k, _)| *k == r) {
            Some((_, n)) => *n += 1,
            None => counts.push((r, 1)),
        }
    }
    let key = |r: &str, n: usize| (n, interactive(r) && r != "AXStaticText");
    let mut pick = counts[0];
    for &(r, n) in &counts[1..] {
        if key(r, n) > key(pick.0, pick.1) {
            pick = (r, n);
        }
    }
    let mut group: Vec<usize> = group.into_iter().filter(|&i| role(&candidates[i]) == pick.0).collect();
    // Stable sort by (row, x), as Python's sorted.
    group.sort_by(|&a, &b| {
        let ka = (row(&candidates[a]), num(&candidates[a], "x", 0.0));
        let kb = (row(&candidates[b]), num(&candidates[b], "x", 0.0));
        ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
    });
    if group.is_empty() {
        return None;
    }
    let i = if ord == -1 { group.len() as i64 - 1 } else { ord - 1 };
    let i = usize::try_from(i).ok().filter(|i| *i < group.len())?;
    Some((group[i], best))
}

/// A resolved target, in frame pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub x: i64,
    pub y: i64,
    pub label: String,
    /// "ax", "ax+choice" or "grounder:<name>".
    pub via: String,
    pub ms: f64,
    pub score: f64,
    pub role: String,
}

/// The client's accessibility elements for the session's app, in frame px.
/// None: the client cannot answer.
pub trait AxSource: Send + Sync {
    fn query(&self) -> BoxFut<'_, Option<Vec<Element>>>;
}

/// Ask a vision model for one `click X Y` line on the newest frame.
pub struct ProviderGrounder {
    pub name: String,
    provider: Box<dyn Provider>,
    pub calls: Mutex<u64>,
}

impl ProviderGrounder {
    pub fn new(provider: Box<dyn Provider>) -> Self {
        Self {
            name: provider.name().to_string(),
            provider,
            calls: Mutex::new(0),
        }
    }

    /// The prompt for `target` on a frame of this size.
    pub fn prompt(&self, target: &str, width: u32, height: u32) -> String {
        let units = if self.provider.coordinate_space() == CoordinateSpace::Norm1000 {
            format!("on a 0-{GRID} grid (0 0 top-left, {GRID} {GRID} bottom-right)")
        } else {
            format!("in screenshot pixels (the screenshot is {width}x{height})")
        };
        format!(
            "Click the center of: {target}.\nReply with exactly one line `click X Y` {units}, or `say \"not found\"` if it is not visible."
        )
    }

    pub async fn locate(&self, target: &str, frame: &ScreenFrame) -> Option<(i64, i64)> {
        let (w, h) = (frame.width(), frame.height());
        let grid = self.provider.coordinate_space() == CoordinateSpace::Norm1000;
        let req = Request {
            messages: vec![
                Message::system("You are a GUI grounding model. Output one command line only."),
                Message::user(self.prompt(target, w, h)),
            ],
            images: vec![frame.image.clone()],
            max_tokens: 200,
        };
        *self.calls.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        let mut text = String::new();
        let mut stream = self.provider.stream(req);
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(StreamEvent::Text(t)) => text.push_str(&t),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        for line in text.lines() {
            let parsed = if grid {
                let b = Bounds {
                    width: Some(GRID + 1),
                    height: Some(GRID + 1),
                };
                match parse_line(line, b, 0, None, KeyHost::local()) {
                    Some(Parsed::Command(c)) => Some(grid_to_frame(c, i64::from(w), i64::from(h))),
                    other => other,
                }
            } else {
                let b = Bounds {
                    width: Some(i64::from(w)),
                    height: Some(i64::from(h)),
                };
                parse_line(line, b, 0, None, KeyHost::local())
            };
            if let Some(Parsed::Command(c)) = parsed
                && POINTER.contains(&c.verb.as_str())
                && c.args.contains_key("x")
            {
                return Some((c.int("x"), c.int("y")));
            }
        }
        None
    }
}

/// How long to wait between AX reads while the target may be about to appear.
pub const AX_POLL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResolverStats {
    pub ax: u64,
    pub ax_choice: u64,
    pub grounder: u64,
    pub miss: u64,
}

/// Tiers: AX fuzzy match (free, ms) -> a choice question over the numbered
/// AX table (the decider, text only) -> pixel grounder on the frame.
pub struct Resolver {
    pub ax: Option<Arc<dyn AxSource>>,
    pub grounder: Option<ProviderGrounder>,
    pub frame: Box<dyn Fn() -> Option<Arc<ScreenFrame>> + Send + Sync>,
    /// A decider; None disables the choice tier.
    pub chooser: Option<Arc<dyn Decider>>,
    pub max_choices: usize,
    /// The client's pushed tables: a matching push wakes a fresh AX read.
    pub elements: Option<Arc<ElementStore>>,
    pub poll: Duration,
    pub stats: Mutex<ResolverStats>,
}

fn found(c: &Element, via: &str, t0: Instant, score: f64) -> Found {
    Found {
        x: (num(c, "x", 0.0) + num(c, "w", 0.0) / 2.0) as i64,
        y: (num(c, "y", 0.0) + num(c, "h", 0.0) / 2.0) as i64,
        label: describe(c),
        via: via.into(),
        ms: t0.elapsed().as_secs_f64() * 1000.0,
        score,
        role: role(c).to_string(),
    }
}

/// Same contents (a pushed `unchanged` only moves frame_seq on).
fn same_table(a: Option<&ElementTable>, b: Option<&ElementTable>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.table == b.table && a.elements == b.elements && a.truncated == b.truncated,
        _ => false,
    }
}

impl Resolver {
    pub fn new(
        ax: Option<Arc<dyn AxSource>>,
        grounder: Option<ProviderGrounder>,
        frame: Box<dyn Fn() -> Option<Arc<ScreenFrame>> + Send + Sync>,
        chooser: Option<Arc<dyn Decider>>,
        elements: Option<Arc<ElementStore>>,
    ) -> Self {
        Self {
            ax,
            grounder,
            frame,
            chooser,
            max_choices: 40,
            elements,
            poll: AX_POLL,
            stats: Mutex::new(ResolverStats::default()),
        }
    }

    fn count(&self, f: impl FnOnce(&mut ResolverStats)) {
        f(&mut self.stats.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn stats(&self) -> ResolverStats {
        *self.stats.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The numbered choice question for `target` over the usable elements
    /// in reading order: the options and the elements they name.
    pub fn choice(&self, target: &str, cands: &[Element]) -> Option<(Question, Vec<Element>)> {
        let mut usable: Vec<Element> = cands
            .iter()
            .filter(|c| num(c, "w", 0.0) > 0.0 && num(c, "h", 0.0) > 0.0)
            .take(self.max_choices)
            .cloned()
            .collect();
        if usable.is_empty() {
            return None;
        }
        // Reading order, numbered, so "second" and "below X" are answerable.
        usable.sort_by(|a, b| {
            (row(a), num(a, "x", 0.0))
                .partial_cmp(&(row(b), num(b, "x", 0.0)))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut options: Vec<String> = usable
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let value = match c.get("value") {
                    Some(Value::String(v)) if !v.is_empty() => {
                        format!(" = {}", py_repr(&v.chars().take(40).collect::<String>()))
                    }
                    _ => String::new(),
                };
                format!("{}. {}{value}", i + 1, describe(c))
            })
            .collect();
        options.push("none of these".into());
        let q = Question {
            name: "target".into(),
            kind: Kind::Choice,
            instructions: format!(
                "Elements of the app on screen, in reading order (top to bottom). Which one does the user mean by: {}?",
                py_repr(target)
            ),
            options: Some(options),
            levels: None,
        };
        Some((q, usable))
    }

    async fn choose(&self, target: &str, cands: &[Element]) -> Option<Element> {
        let chooser = self.chooser.as_ref()?;
        let (q, usable) = self.choice(target, cands)?;
        let options = q.options.clone().unwrap_or_default();
        let answers = tokio::time::timeout(
            Duration::from_secs(6),
            chooser.decide(std::slice::from_ref(&q), DecideInput::default()),
        )
        .await
        .ok()?
        .ok()?;
        let a = answers.first()?;
        let choice = a.choice.as_deref().filter(|c| !c.is_empty() && *c != "none of these")?;
        let p = a
            .probabilities
            .as_ref()
            .and_then(|ps| ps.iter().find(|(k, _)| k == choice).map(|(_, p)| *p))
            .unwrap_or(a.confidence.unwrap_or(1.0));
        if p < 0.4 {
            return None;
        }
        let i = options.iter().position(|o| o == choice)?;
        usable.get(i).cloned()
    }

    /// A pushed table that matches wakes a fresh AX read early; its own
    /// coordinates are never used.
    async fn wait_for_retry(&self, target: &str, previous: Option<Arc<ElementTable>>, delay: Duration) {
        let Some(store) = &self.elements else {
            tokio::time::sleep(delay).await;
            return;
        };
        let end = tokio::time::Instant::now() + delay;
        let mut previous = previous;
        while tokio::time::Instant::now() < end {
            let latest = store.latest();
            if !same_table(latest.as_deref(), previous.as_deref()) {
                if let Some(t) = &latest {
                    let els: Vec<Element> = t.elements.iter().map(|(_, e)| e.clone()).collect();
                    if match_ax(target, &els, 0.5).is_some() {
                        return;
                    }
                }
                previous = latest;
            }
            tokio::time::sleep(Duration::from_millis(5).min(end - tokio::time::Instant::now())).await;
        }
    }

    /// AX first (retrying briefly: the element may be about to appear),
    /// then the choice question, then the grounder.
    pub async fn find(&self, target: &str, wait: Duration) -> Option<Found> {
        let t0 = Instant::now();
        let deadline = t0 + wait;
        let mut cands: Option<Vec<Element>> = None;
        if let Some(ax) = &self.ax {
            loop {
                // A table can arrive while the client is answering ax.query.
                let previous = self.elements.as_ref().and_then(|e| e.latest());
                let Some(got) = ax.query().await else {
                    cands = None;
                    break; // the client cannot answer AX queries
                };
                if let Some((i, s)) = match_ax(target, &got, 0.5) {
                    self.count(|s| s.ax += 1);
                    return Some(found(&got[i], "ax", t0, s));
                }
                cands = Some(got);
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                self.wait_for_retry(target, previous, self.poll.min(deadline - now))
                    .await;
            }
        }
        if let Some(c) = cands.as_ref().filter(|c| !c.is_empty())
            && let Some(e) = self.choose(target, c).await
        {
            self.count(|s| s.ax_choice += 1);
            return Some(found(&e, "ax+choice", t0, 0.8));
        }
        if let (Some(g), Some(frame)) = (&self.grounder, (self.frame)()) {
            let pt = tokio::time::timeout(Duration::from_secs(15), g.locate(target, &frame))
                .await
                .ok()
                .flatten();
            if let Some((x, y)) = pt {
                self.count(|s| s.grounder += 1);
                return Some(Found {
                    x,
                    y,
                    label: target.to_string(),
                    via: format!("grounder:{}", g.name),
                    ms: t0.elapsed().as_secs_f64() * 1000.0,
                    score: 0.7,
                    role: String::new(),
                });
            }
        }
        self.count(|s| s.miss += 1);
        None
    }
}
