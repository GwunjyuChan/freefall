//! URL rules for `open` (src/freefall/open_links.py). No DNS, no network.

use std::sync::LazyLock;

use regex::Regex;

use super::text::printable;

pub const REFUSED: &str = "open_scheme_refused: use an HTTP or HTTPS link or a mailto draft";
pub const INVALID: &str = "open_invalid_url: check the address and encode spaces as %20";

pub static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());
static BAD_CHARS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\s\x1c-\x1f\\"<>]"#).unwrap());
static MAILTO_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^@/:,;?&%]+@[\w.-]+$").unwrap());

/// Percent-decoding as Python's `unquote` (invalid escapes stay as is,
/// invalid UTF-8 becomes U+FFFD).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(v) = hex {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A '%' not followed by two hex digits.
fn bad_percent(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len()).any(|i| {
        b[i] == b'%'
            && !(b.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
    })
}

struct Split<'a> {
    netloc: &'a str,
    path: &'a str,
    query: &'a str,
}

/// urllib.parse.urlsplit, the parts used here.
fn urlsplit(url: &str) -> Split<'_> {
    let rest = &url[url.find(':').map_or(0, |i| i + 1)..];
    let (netloc, rest) = if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(['/', '?', '#']).unwrap_or(r.len());
        (&r[..end], &r[end..])
    } else {
        ("", rest)
    };
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Split { netloc, path, query }
}

/// The host and port of a netloc as urlsplit reports them; Err for what
/// urlsplit refuses (a bad IPv6 literal, a port out of range or not a number).
fn host_port(netloc: &str) -> Result<(Option<String>, Option<u32>), ()> {
    let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let (host, port) = if let Some(r) = hostinfo.strip_prefix('[') {
        let end = r.find(']').ok_or(())?;
        let after = &r[end + 1..];
        (Some(r[..end].to_lowercase()), after.strip_prefix(':'))
    } else {
        if hostinfo.contains(']') {
            return Err(());
        }
        match hostinfo.split_once(':') {
            Some((h, p)) => (Some(h.to_lowercase()), Some(p)),
            None => (Some(hostinfo.to_lowercase()), None),
        }
    };
    let host = host.filter(|h| !h.is_empty());
    let port = match port {
        None | Some("") => None,
        Some(p) => {
            if !p.bytes().all(|c| c.is_ascii_digit()) {
                return Err(());
            }
            let v: u32 = p.parse().map_err(|_| ())?;
            if v > 65535 {
                return Err(());
            }
            Some(v)
        }
    };
    Ok((host, port))
}

static DOMAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)+[a-zA-Z]{2,63}$").unwrap());

/// An `open` target that is a link: a bare domain (`example.com/x`) gets
/// https://, an explicit scheme stays as written (even when invalid, so the
/// planner never retries it). None for app and folder names.
pub fn instant_link(name: &str) -> Option<String> {
    let host = name.split(['/', '#', '?']).next().unwrap_or("");
    let (domain, port) = host.split_once(':').unwrap_or((host, ""));
    let lower = domain.to_lowercase();
    // Keep bundle identifiers and common local names such as Notes.app.
    let mut local =
        ["com.", "org.", "net.", "io."].iter().any(|p| lower.starts_with(p)) && domain.matches('.').count() >= 2;
    local |= [".app", ".exe", ".txt", ".md", ".pdf", ".docx", ".xlsx"]
        .iter()
        .any(|s| lower.ends_with(s));
    let decimal = port.chars().all(|c| super::text::digit_value(c).is_some());
    if !local && DOMAIN.is_match(domain) && decimal {
        return Some(format!("https://{name}"));
    }
    SCHEME.is_match(name).then(|| name.to_string())
}

/// None for plain app and folder names (the client resolves them) and good
/// links; else why `open` refuses the link.
pub fn link_error(name: &str) -> Option<&'static str> {
    let name = super::text::py_strip(name);
    if !SCHEME.is_match(name) {
        return None;
    }
    let scheme = name.split(':').next().unwrap_or("").to_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
        return Some(REFUSED);
    }
    if BAD_CHARS.is_match(name) || bad_percent(name) || !printable(&percent_decode(name)) {
        return Some(INVALID);
    }
    let url = urlsplit(name);
    if scheme == "mailto" {
        if name[7..].starts_with("//") || name.contains('#') || !MAILTO_PATH.is_match(url.path) {
            return Some(INVALID);
        }
        if !url.query.is_empty()
            && url.query.split('&').any(|field| {
                let key = field.split('=').next().unwrap_or("").to_lowercase();
                !matches!(key.as_str(), "subject" | "body") || !field.contains('=')
            })
        {
            return Some(INVALID);
        }
        return None;
    }
    // Python's urlsplit lower-cases the scheme check for http(s) only by
    // value; a mixed-case scheme still splits the same way.
    match host_port(url.netloc) {
        Err(()) => Some(INVALID),
        Ok((host, port)) => {
            let bad = host.is_none()
                || url.netloc.contains('@')
                || url.netloc.contains('%')
                || port == Some(0)
                || url.netloc.ends_with(':');
            bad.then_some(INVALID)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        assert_eq!(link_error("Safari"), None);
        assert_eq!(link_error("https://example.com/a?b=c"), None);
        assert_eq!(link_error("mailto:sam@example.com?subject=Hi&body=Notes"), None);
        assert_eq!(link_error("file:///etc/passwd"), Some(REFUSED));
        assert_eq!(link_error("https://exa mple.com"), Some(INVALID));
        assert_eq!(link_error("https://user@example.com"), Some(INVALID));
        assert_eq!(link_error("https://example.com:0/"), Some(INVALID));
        assert_eq!(link_error("mailto:sam@example.com?cc=x@example.org"), Some(INVALID));
        assert_eq!(link_error("https://a.com/%zz"), Some(INVALID));
    }
}
