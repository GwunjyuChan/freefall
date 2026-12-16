//! Scrub credentials from text before it is shown or logged (redact.py).
//!
//! Provider gateways sometimes echo the request back in an error: the key in
//! a `?key=` query, an `Authorization: Bearer ...` header, or the raw key in
//! a message. [`redact`] replaces every given secret value and common token
//! shapes with `[redacted]`, and keeps the rest (status codes, error types,
//! plain messages) so errors stay useful. The patterns are generated from
//! the Python code (`scripts/gen_safety_rules.py`).

use std::sync::LazyLock;

use crate::pyre::PyRegex;
pub use crate::redact_rules::{MARK, MAX_SCAN, MIN_SECRET_LEN, SECRET_SUFFIXES};

static PATTERNS: LazyLock<Vec<(PyRegex, &'static str)>> = LazyLock::new(|| {
    crate::redact_rules::PATTERNS
        .iter()
        .map(|(r, repl)| (r.compile(), *repl))
        .collect()
});

fn is_py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// user:password@ in a URL token: scrub from the first `://` to the last `@`.
fn scrub_url_credentials(token: &str) -> String {
    let Some(start) = token.find("://") else {
        return token.to_string();
    };
    match token.rfind('@') {
        Some(at) if at >= start + 3 => format!("{}://{MARK}{}", &token[..start], &token[at..]),
        _ => token.to_string(),
    }
}

/// `text` with the `secrets` values, URL credentials and token shapes
/// scrubbed. Values shorter than 8 characters are not keys and are left alone.
pub fn redact(text: &str, secrets: &[String]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut text: String = text.chars().take(MAX_SCAN).collect();
    // Longest first: replacing a short prefix value first would leave the
    // tail of a longer secret it prefixes visible.
    let mut values: Vec<&String> = secrets.iter().filter(|v| v.chars().count() >= MIN_SECRET_LEN).collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.chars().count()));
    values.dedup();
    for v in values {
        if text.contains(v.as_str()) {
            text = text.replace(v.as_str(), MARK);
        }
    }
    if text.contains("://") {
        let mut out = String::with_capacity(text.len());
        let mut token = String::new();
        for c in text.chars() {
            if is_py_space(c) {
                if !token.is_empty() {
                    out.push_str(&scrub_url_credentials(&token));
                    token.clear();
                }
                out.push(c);
            } else {
                token.push(c);
            }
        }
        out.push_str(&scrub_url_credentials(&token));
        text = out;
    }
    for (re, repl) in PATTERNS.iter() {
        text = re.sub(&text, *repl).into_owned();
    }
    text
}

/// Is `name` an environment variable that holds a secret by its name?
pub fn secret_env_name(name: &str) -> bool {
    let upper = name.to_uppercase();
    SECRET_SUFFIXES.iter().any(|s| upper.ends_with(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_like_python() {
        let key = format!("sk-proj-{}", "A".repeat(22));
        assert_eq!(
            redact(&format!("bad key abcd1234efgh and {key}."), &["abcd1234efgh".into()]),
            "bad key [redacted] and [redacted]."
        );
        assert_eq!(
            redact("Authorization: Bearer abcdefghij", &[]),
            "Authorization: Bearer [redacted]"
        );
        assert_eq!(
            redact("GET https://x.y/?key=abc123&q=1", &[]),
            "GET https://x.y/?key=[redacted]&q=1"
        );
        assert_eq!(
            redact("proxy http://u:p@ss@host:8080 down", &[]),
            "proxy http://[redacted]@host:8080 down"
        );
    }
}
