//! Python `re` patterns with Python's meaning, on fancy-regex.
//!
//! The safety and redaction rules are Python regular expressions. Most of
//! the syntax means the same in Rust, but not all of it:
//!
//! - `\s`: Python also matches the separators \x1c-\x1f;
//! - `\w` (and so `\b`): Python means letters, numbers and `_` only, while
//!   Rust also counts combining marks, connector punctuation and other
//!   alphabetic symbols as word characters;
//! - with IGNORECASE, Python lets `İ` and `ı` match `i` (it compares simple
//!   lowercase and uppercase mappings; Rust compares case folds).
//!
//! [`translate`] rewrites those, so a rule matches exactly where the Python
//! rule matches. Lookarounds, backreferences and possessive quantifiers
//! need fancy-regex.

use std::borrow::Cow;

use fancy_regex::{Regex, Replacer};

const WORD: &str = r"\p{L}\p{N}_";
const SPACE: &str = r"\s\x1c-\x1f";
const DOTTED_I: &str = r"\x{130}\x{131}";

/// Python flags used by the rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub ignore_case: bool,
    pub multiline: bool,
    pub verbose: bool,
}

impl Flags {
    /// From Python's `pattern.flags` bits (re.I 2, re.M 8, re.X 64).
    pub const fn from_bits(bits: u32) -> Self {
        Self {
            ignore_case: bits & 2 != 0,
            multiline: bits & 8 != 0,
            verbose: bits & 64 != 0,
        }
    }
}

/// A pattern as the Python brain writes it, with its `re` flag bits.
#[derive(Clone, Copy, Debug)]
pub struct Rule {
    pub pattern: &'static str,
    pub flags: u32,
}

impl Rule {
    pub fn compile(&self) -> PyRegex {
        PyRegex::new(self.pattern, Flags::from_bits(self.flags))
    }
}

pub const NONE: Flags = Flags::from_bits(0);
pub const I: Flags = Flags::from_bits(2);

/// Does the body of a character set (between `[` and `]`, without a leading
/// `^`) contain `i` or `I`, as a literal or inside a range?
fn set_has_i(items: &[(char, bool)]) -> bool {
    let mut k = 0;
    while k < items.len() {
        let (c, escaped) = items[k];
        if k + 2 < items.len() && items[k + 1] == ('-', false) && !escaped {
            let hi = items[k + 2].0;
            if (c..=hi).contains(&'i') || (c..=hi).contains(&'I') {
                return true;
            }
            k += 3;
            continue;
        }
        if !escaped && (c == 'i' || c == 'I') {
            return true;
        }
        k += 1;
    }
    false
}

/// A Python pattern in Rust syntax, with Python's `\s`, `\S`, `\w`, `\W`,
/// `\b`, `\B` and (with `ignore_case`) its dotted and dotless i.
pub fn translate(pattern: &str, ignore_case: bool) -> String {
    let mut out = String::with_capacity(pattern.len() * 2);
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    // Inside a set: where it opened in `out`, and its literal items.
    let mut set: Option<Vec<(char, bool)>> = None;
    let mut set_first = false;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c == '\\' {
            let Some(&e) = chars.get(i) else {
                out.push('\\');
                break;
            };
            i += 1;
            set_first = false;
            let in_set = set.is_some();
            match (e, in_set) {
                ('s', false) => out.push_str(&format!("[{SPACE}]")),
                ('s', true) => out.push_str(SPACE),
                ('S', false) => out.push_str(&format!("[^{SPACE}]")),
                ('w', false) => out.push_str(&format!("[{WORD}]")),
                ('w', true) => out.push_str(WORD),
                ('W', false) => out.push_str(&format!("[^{WORD}]")),
                ('b', false) => out.push_str(&format!("(?:(?<=[{WORD}])(?![{WORD}])|(?<![{WORD}])(?=[{WORD}]))")),
                ('B', false) => out.push_str(&format!("(?:(?<=[{WORD}])(?=[{WORD}])|(?<![{WORD}])(?![{WORD}]))")),
                ('S' | 'W', true) => panic!("negated class escape inside a set is not translated: {pattern}"),
                _ => {
                    out.push('\\');
                    out.push(e);
                    if let Some(items) = set.as_mut() {
                        items.push((e, true));
                    }
                }
            }
            continue;
        }
        if let Some(items) = set.as_mut() {
            if c == '^' && set_first && items.is_empty() {
                out.push(c);
                continue;
            }
            if c == ']' && !(set_first && items.is_empty()) {
                if ignore_case && set_has_i(items) {
                    out.push_str(DOTTED_I);
                }
                set = None;
                out.push(']');
                continue;
            }
            set_first = false;
            if c == '[' {
                out.push_str("\\["); // literal in Python, a nested set in Rust
            } else {
                out.push(c);
            }
            items.push((c, false));
            continue;
        }
        match c {
            '[' => {
                set = Some(Vec::new());
                set_first = true;
                out.push('[');
            }
            'i' | 'I' if ignore_case => out.push_str(&format!("[iI{DOTTED_I}]")),
            _ => out.push(c),
        }
    }
    out
}

/// A compiled Python pattern.
#[derive(Debug)]
pub struct PyRegex {
    re: Regex,
}

impl PyRegex {
    pub fn new(pattern: &str, flags: Flags) -> Self {
        let mut p = String::new();
        if flags.ignore_case {
            p.push_str("(?i)");
        }
        if flags.multiline {
            p.push_str("(?m)");
        }
        if flags.verbose {
            p.push_str("(?x)");
        }
        p.push_str(&translate(pattern, flags.ignore_case));
        let re = Regex::new(&p).unwrap_or_else(|e| panic!("bad rule pattern {pattern:?}: {e}"));
        Self { re }
    }

    /// `pattern.search(text) is not None`. A search that runs out of its
    /// backtracking budget counts as a match: the rules fail closed.
    pub fn search(&self, text: &str) -> bool {
        self.re.is_match(text).unwrap_or(true)
    }

    /// `pattern.match(text)`: a match that starts at 0.
    pub fn matches_at_start(&self, text: &str) -> bool {
        match self.re.find(text) {
            Ok(Some(m)) => m.start() == 0,
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// `pattern.sub(repl, text)`; `$1` / `${1}` in `repl` is a group.
    pub fn sub<'t>(&self, text: &'t str, repl: impl Replacer) -> Cow<'t, str> {
        self.re.replace_all(text, repl)
    }

    pub fn inner(&self) -> &Regex {
        &self.re
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_classes() {
        let b = PyRegex::new(r"\bsend\b", NONE);
        assert!(b.search("send it"));
        // A combining mark is not a word character in Python.
        assert!(b.search("send\u{301}"));
        assert!(!b.search("sending"));
        assert!(PyRegex::new(r"a\sb", NONE).search("a\x1fb"));
        let set = PyRegex::new(r"[^\s,]+", NONE);
        assert_eq!(set.inner().find("\x1cab").unwrap().unwrap().as_str(), "ab");
        assert!(PyRegex::new(r"[]x]", NONE).search("]"));
        assert!(PyRegex::new(r"[[x]", NONE).search("["));
        assert!(PyRegex::new(r"\$\([^)]*+\)", NONE).search("$(curl x)"));
        assert!(PyRegex::new(r#"(['"])([\w./-]*)\1"#, NONE).search("'ab'"));
    }

    #[test]
    fn python_ignore_case() {
        let sudo = PyRegex::new(r"\bdiskutil\b", I);
        assert!(sudo.search("DİSKUTİL"));
        assert!(sudo.search("dıskutıl"));
        assert!(PyRegex::new(r"[a-z]+x", I).search("İx"));
        assert!(!PyRegex::new(r"^[^a-z]$", I).search("İ"));
        assert!(PyRegex::new(r"\bsudo\b", I).search("ſudo"));
    }
}
