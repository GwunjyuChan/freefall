//! Command lines out of streamed model text (first part of commands.py).
//!
//! [`LineSplitter`] hands out each line the moment its newline arrives, as the
//! Python brain does. [`classify`] recognises the command verb with the same
//! leniency (bullets, numbering, backticks, smart quotes, `click(10, 20)`).
//! Argument validation, coordinate conversion and the safety gate come with
//! milestone M1; until then a line is only classified, never executed.

/// Every verb of the line grammar (commands.py VERBS).
pub const VERBS: &[&str] = &[
    "answer",
    "arrow",
    "box",
    "card",
    "circle",
    "clear",
    "click",
    "copy",
    "done",
    "double",
    "drag",
    "ellipse",
    "erase",
    "focus",
    "highlight",
    "hold",
    "ink",
    "inspect",
    "label",
    "line",
    "marker",
    "move",
    "note",
    "open",
    "pen",
    "point",
    "press",
    "release",
    "say",
    "scroll",
    "step",
    "stroke",
    "task",
    "text",
    "type",
    "wait",
];

/// commands.py VERB_ALIASES.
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

/// Verbs that change the outside world (commands.py MUTATING, coordinate forms).
pub const MUTATING: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "copy",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// A line that starts with a command verb: `verb` is the canonical verb,
    /// `text` the cleaned line.
    Command { verb: String, text: String },
    /// Anything else the model wrote (ignored, kept for logs).
    Prose(String),
}

/// Splits streamed text into complete lines.
#[derive(Default)]
pub struct LineSplitter {
    buf: String,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, text: &str) -> Vec<String> {
        self.buf.push_str(text);
        let mut out = Vec::new();
        while let Some(i) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=i).collect();
            out.push(line.trim_end_matches(['\n', '\r']).to_string());
        }
        out
    }

    /// The last line, which may have no newline.
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buf);
        (!rest.trim().is_empty()).then(|| rest.trim_end_matches('\r').to_string())
    }
}

fn smart_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{201c}' | '\u{201d}' | '\u{201e}' => '"',
            '\u{2018}' | '\u{2019}' => '\'',
            c => c,
        })
        .collect()
}

/// commands.py `_clean`: drop one leading bullet, number or backtick run,
/// trailing backticks, and turn `click(10, 20);` into `click 10, 20`.
pub fn clean(line: &str) -> String {
    let s = smart_quotes(line);
    let s = s.trim();
    let mut s = strip_prefix_marker(s).to_string();
    s = s.trim_end_matches('`').trim().to_string();
    if let Some(open) = s.find('(') {
        let name = &s[..open];
        let tail = s[open + 1..].trim_end();
        let tail = tail.strip_suffix(';').unwrap_or(tail).trim_end();
        if !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
            && let Some(args) = tail.strip_suffix(')')
        {
            s = format!("{name} {args}");
        }
    }
    s
}

fn strip_prefix_marker(s: &str) -> &str {
    // [-*•>]+\s*
    let bullets = s.trim_start_matches(['-', '*', '•', '>']);
    if bullets.len() != s.len() {
        return bullets.trim_start();
    }
    // \d+[.)]\s+
    let digits = s.trim_start_matches(|c: char| c.is_ascii_digit());
    if digits.len() != s.len()
        && let Some(rest) = digits.strip_prefix(['.', ')'])
        && rest.starts_with(char::is_whitespace)
    {
        return rest.trim_start();
    }
    // `+
    s.trim_start_matches('`')
}

/// Classify one line of model output.
pub fn classify(line: &str) -> Option<Line> {
    let s = clean(line);
    if s.is_empty() || s.starts_with('#') || s.starts_with("//") {
        return None;
    }
    let word: String = s.chars().take_while(|c| c.is_ascii_alphabetic() || *c == '_').collect();
    if word.is_empty() {
        return Some(Line::Prose(s));
    }
    let next = s[word.len()..].chars().next();
    if next.is_some_and(|c| c.is_alphanumeric()) {
        return Some(Line::Prose(s));
    }
    let lower = word.to_lowercase();
    let verb = VERB_ALIASES
        .iter()
        .find(|(a, _)| *a == lower)
        .map(|(_, v)| v.to_string())
        .unwrap_or(lower);
    if !VERBS.contains(&verb.as_str()) {
        return Some(Line::Prose(s));
    }
    // "Move the mouse to the button." is prose, not a command.
    let rest = s[word.len()..].trim();
    if word.starts_with(|c: char| c.is_ascii_uppercase())
        && rest
            .split_whitespace()
            .next()
            .is_some_and(|w| w.chars().all(|c| c.is_alphabetic()))
        && !matches!(verb.as_str(), "press" | "open" | "type" | "say" | "done" | "note")
    {
        return Some(Line::Prose(s));
    }
    Some(Line::Command { verb, text: s })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(line: &str) -> Option<(String, String)> {
        match classify(line) {
            Some(Line::Command { verb, text }) => Some((verb, text)),
            _ => None,
        }
    }

    #[test]
    fn splitter_hands_out_complete_lines() {
        let mut s = LineSplitter::new();
        assert!(s.feed("click 1").is_empty());
        assert_eq!(s.feed(" 2\r\nwait 5\npre"), vec!["click 1 2", "wait 5"]);
        assert_eq!(s.finish().as_deref(), Some("pre"));
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn lenient_like_python() {
        assert_eq!(cmd("- click 10 20"), Some(("click".into(), "click 10 20".into())));
        assert_eq!(cmd("2. press cmd+l"), Some(("press".into(), "press cmd+l".into())));
        assert_eq!(
            cmd("`type \u{201c}hi\u{201d}`"),
            Some(("type".into(), "type \"hi\"".into()))
        );
        assert_eq!(cmd("click(10, 20);"), Some(("click".into(), "click 10, 20".into())));
        assert_eq!(
            cmd("doubleclick 5 5"),
            Some(("double".into(), "doubleclick 5 5".into()))
        );
        assert_eq!(cmd("ink box 1 2 3 4"), Some(("ink".into(), "ink box 1 2 3 4".into())));
    }

    #[test]
    fn prose_and_comments() {
        assert_eq!(classify("   "), None);
        assert_eq!(classify("# heading"), None);
        assert!(matches!(classify("I will open Safari."), Some(Line::Prose(_))));
        assert!(matches!(
            classify("Move the mouse to the button."),
            Some(Line::Prose(_))
        ));
        assert!(matches!(classify("clicking now"), Some(Line::Prose(_))));
        assert_eq!(cmd("Press cmd+l").map(|c| c.0), Some("press".into()));
    }
}
