//! Quoting and text checks shared by the line grammar (commands.py helpers).

/// Python's `str.isprintable` for one character: false for control, format,
/// private-use and separator characters other than the plain space.
/// Unassigned code points (also non-printable in Python) are not tracked.
pub fn char_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let u = c as u32;
    let format = matches!(u,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB
        | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001
        | 0xE0020..=0xE007F);
    let private = matches!(u, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    let nonchar = (u & 0xFFFE) == 0xFFFE || (0xFDD0..=0xFDEF).contains(&u);
    !(format || private || nonchar)
}

pub fn printable(s: &str) -> bool {
    s.chars().all(char_printable)
}

/// Double-quoted, with the escapes [`unquote`] (and the Swift parser) read.
pub fn quote(text: &str) -> String {
    let s = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{s}\"")
}

/// A quoted string's text with `\n \t \" \' \\` read; anything else as is.
pub fn unquote(text: &str) -> String {
    let s = py_strip(text);
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 && chars[0] == chars[chars.len() - 1] && (chars[0] == '"' || chars[0] == '\'') {
        let inner = &chars[1..chars.len() - 1];
        let mut out = String::new();
        let mut i = 0;
        while i < inner.len() {
            let ch = inner[i];
            if ch == '\\' && i + 1 < inner.len() {
                match inner[i + 1] {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                i += 2;
                continue;
            }
            out.push(ch);
            i += 1;
        }
        return out;
    }
    s.to_string()
}

/// True when `text` opens a quote that never closes (a cut-off line).
pub fn unterminated_quote(text: &str) -> bool {
    let chars: Vec<char> = py_strip(text).chars().collect();
    let Some(&q) = chars.first() else { return false };
    if q != '"' && q != '\'' {
        return false;
    }
    let mut i = 1;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == q {
            return false;
        }
        i += 1;
    }
    true
}

/// `len(s)` in Python: characters, not bytes.
pub fn clen(s: &str) -> usize {
    s.chars().count()
}

/// Python `" ".join(s.split())`.
pub fn squash(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

static DIGIT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"^\d$").unwrap());

/// A Unicode decimal digit's value, as Python's `\d`, `int()` and `float()`
/// read it. Every run of Nd code points is a whole number of 0-9 sets.
pub fn digit_value(c: char) -> Option<u32> {
    if c.is_ascii_digit() {
        return Some(c as u32 - '0' as u32);
    }
    let is_digit = |c: char| DIGIT.is_match(c.encode_utf8(&mut [0; 4]));
    if !is_digit(c) {
        return None;
    }
    let mut k = 0;
    let mut u = c as u32;
    while let Some(p) = u.checked_sub(1).and_then(char::from_u32) {
        if !is_digit(p) {
            break;
        }
        k += 1;
        u -= 1;
    }
    Some(k % 10)
}

/// Unicode digits as ASCII (other characters unchanged).
pub fn ascii_digits(s: &str) -> String {
    s.chars()
        .map(|c| digit_value(c).map_or(c, |d| char::from_digit(d, 10).unwrap()))
        .collect()
}

/// Python `int(s)` for a string of `\d` digits.
pub fn int(s: &str) -> Option<i64> {
    ascii_digits(s).parse().ok()
}

/// Python `float(t)` then `round()` within the 32-bit range, for a token that
/// matches `-?\d+(\.\d+)?` (Unicode digits too). Python rounds half to even.
pub fn number(t: &str) -> Option<i64> {
    let t = &ascii_digits(t);
    let bytes = t.as_bytes();
    let body = t.strip_prefix('-').unwrap_or(t);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(int) || frac.is_some_and(|f| !digits(f)) || bytes.is_empty() {
        return None;
    }
    let v: f64 = t.parse().ok()?;
    if !(-(2f64.powi(31))..=2f64.powi(31) - 1.0).contains(&v) {
        return None;
    }
    Some(v.round_ties_even() as i64)
}

/// Python's `str.strip()`: Unicode whitespace plus the \x1c-\x1f separators.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
}

/// Python's `repr()` of a string, as error messages quote user text.
pub fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if !char_printable(c) => {
                let u = c as u32;
                if u < 0x100 {
                    out.push_str(&format!("\\x{u:02x}"));
                } else if u < 0x10000 {
                    out.push_str(&format!("\\u{u:04x}"));
                } else {
                    out.push_str(&format!("\\U{u:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// The first `n` characters (Python `s[:n]`).
pub fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_round_trips() {
        for s in ["plain", "a \"b\" c", "back\\slash", "two\nlines\tand tab"] {
            assert_eq!(unquote(&quote(s)), s);
        }
        assert_eq!(unquote("'it\\'s'"), "it's");
        assert_eq!(unquote("\"a\\qb\""), "a\\qb");
        assert_eq!(unquote("bare"), "bare");
        assert!(unterminated_quote("\"open"));
        assert!(!unterminated_quote("\"a\\\"b\""));
        assert!(!unterminated_quote("plain"));
    }

    #[test]
    fn numbers_like_python() {
        assert_eq!(number("12"), Some(12));
        assert_eq!(number("2.5"), Some(2));
        assert_eq!(number("3.5"), Some(4));
        assert_eq!(number("-0.5"), Some(0));
        assert_eq!(number("1e3"), None);
        assert_eq!(number("3000000000"), None);
        assert_eq!(number("."), None);
        assert_eq!(number("\u{661}\u{662}"), Some(12));
        assert_eq!(number("\u{1d7d9}"), Some(1));
    }

    #[test]
    fn printable_like_python() {
        assert!(printable("Café 你好 🙂"));
        assert!(!printable("a\u{200b}b"));
        assert!(!printable("tab\there"));
        assert!(!printable("nbsp\u{a0}"));
    }
}
