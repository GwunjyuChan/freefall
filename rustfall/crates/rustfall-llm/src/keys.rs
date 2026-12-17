//! Key names (src/freefall/act/keys.py): canonical names, aliases, modifiers.
//! Here rather than in rustfall-brain so model adapters that emit key names
//! (Gemini Computer Use) can check them; the brain re-exports it as
//! `commands::keys`.
//! Generated from the Python tables; macOS virtual key codes kept for the
//! macOS client (M5).

/// Canonical key name -> macOS virtual key code (ANSI layout).
pub const KEY_CODES: &[(&str, u16)] = &[
    ("a", 0),
    ("s", 1),
    ("d", 2),
    ("f", 3),
    ("h", 4),
    ("g", 5),
    ("z", 6),
    ("x", 7),
    ("c", 8),
    ("v", 9),
    ("b", 11),
    ("q", 12),
    ("w", 13),
    ("e", 14),
    ("r", 15),
    ("y", 16),
    ("t", 17),
    ("o", 31),
    ("u", 32),
    ("i", 34),
    ("p", 35),
    ("l", 37),
    ("j", 38),
    ("k", 40),
    ("n", 45),
    ("m", 46),
    ("1", 18),
    ("2", 19),
    ("3", 20),
    ("4", 21),
    ("6", 22),
    ("5", 23),
    ("9", 25),
    ("7", 26),
    ("8", 28),
    ("0", 29),
    ("=", 24),
    ("+", 24),
    ("-", 27),
    ("]", 30),
    ("[", 33),
    ("'", 39),
    (";", 41),
    ("\\", 42),
    (",", 43),
    ("/", 44),
    (".", 47),
    ("`", 50),
    ("return", 36),
    ("tab", 48),
    ("space", 49),
    ("delete", 51),
    ("escape", 53),
    ("forwarddelete", 117),
    ("home", 115),
    ("end", 119),
    ("pageup", 116),
    ("pagedown", 121),
    ("left", 123),
    ("right", 124),
    ("down", 125),
    ("up", 126),
    ("help", 114),
    ("capslock", 57),
    ("f1", 122),
    ("f2", 120),
    ("f3", 99),
    ("f4", 118),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f8", 100),
    ("f9", 101),
    ("f10", 109),
    ("f11", 103),
    ("f12", 111),
    ("volumeup", 72),
    ("volumedown", 73),
    ("mute", 74),
    ("cmd", 55),
    ("shift", 56),
    ("option", 58),
    ("control", 59),
    ("fn", 63),
    ("rightcmd", 54),
    ("rightshift", 60),
    ("rightoption", 61),
    ("rightcontrol", 62),
];

/// Alias -> canonical name.
pub const ALIASES: &[(&str, &str)] = &[
    ("command", "cmd"),
    ("meta", "cmd"),
    ("super", "cmd"),
    ("win", "cmd"),
    ("⌘", "cmd"),
    ("rightwin", "rightcmd"),
    ("rightalt", "rightoption"),
    ("rightctrl", "rightcontrol"),
    ("alt", "option"),
    ("opt", "option"),
    ("⌥", "option"),
    ("ctrl", "control"),
    ("ctl", "control"),
    ("⌃", "control"),
    ("⇧", "shift"),
    ("enter", "return"),
    ("ret", "return"),
    ("↩", "return"),
    ("esc", "escape"),
    ("backspace", "delete"),
    ("bksp", "delete"),
    ("del", "forwarddelete"),
    ("pgup", "pageup"),
    ("pgdn", "pagedown"),
    ("page_up", "pageup"),
    ("page_down", "pagedown"),
    ("arrowleft", "left"),
    ("arrowright", "right"),
    ("arrowup", "up"),
    ("arrowdown", "down"),
    ("spacebar", "space"),
    ("minus", "-"),
    ("equal", "="),
    ("equals", "="),
    ("comma", ","),
    ("period", "."),
    ("slash", "/"),
    ("backslash", "\\"),
    ("semicolon", ";"),
    ("quote", "'"),
    ("backtick", "`"),
    ("grave", "`"),
    ("plus", "+"),
];

/// Modifier -> CGEventFlags bit.
pub const MODIFIER_FLAGS: &[(&str, u64)] = &[
    ("shift", 0x00020000),
    ("control", 0x00040000),
    ("option", 0x00080000),
    ("cmd", 0x00100000),
    ("fn", 0x00800000),
    ("rightshift", 0x00020000),
    ("rightcontrol", 0x00040000),
    ("rightoption", 0x00080000),
    ("rightcmd", 0x00100000),
];

pub fn is_modifier(key: &str) -> bool {
    MODIFIER_FLAGS.iter().any(|(k, _)| *k == key)
}

fn known(key: &str) -> bool {
    KEY_CODES.iter().any(|(k, _)| *k == key)
}

/// How the brain reads key names: on Windows the literal Delete key is
/// forward delete (keys.py reads `sys.platform`). `local()` follows the
/// brain's OS; a session follows the OS its client named
/// (`BrainConfig::key_host`), since that is where the keys go down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyHost {
    pub windows: bool,
}

impl KeyHost {
    pub fn local() -> Self {
        Self { windows: cfg!(windows) }
    }
}

/// Python's `str.strip()`.
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
}

/// The canonical key name, or None if unknown.
pub fn normalize_key(name: &str, host: KeyHost) -> Option<String> {
    let k = py_strip(name).to_lowercase();
    if k.is_empty() {
        return None;
    }
    if k.chars().count() == 1 && known(&k) {
        return Some(k);
    }
    if host.windows && k == "delete" {
        return Some("forwarddelete".into());
    }
    let k = ALIASES
        .iter()
        .find(|(a, _)| *a == k)
        .map(|(_, c)| c.to_string())
        .unwrap_or(k);
    known(&k).then_some(k)
}

/// "cmd+shift+t" -> ["cmd", "shift", "t"]; None if any key is unknown.
pub fn parse_combo(combo: &str, host: KeyHost) -> Option<Vec<String>> {
    let text = py_strip(combo);
    if text == "+" {
        return None;
    }
    let squeezed = text.replace(' ', "");
    let mut parts: Vec<&str> = squeezed.split('+').collect();
    // "cmd++" means cmd and "+".
    let plus;
    if parts.last() == Some(&"") && text.ends_with("++") {
        parts.truncate(parts.len().saturating_sub(2));
        plus = "+";
        parts.push(plus);
    }
    let mut keys = Vec::new();
    for p in parts {
        if p.is_empty() {
            return None;
        }
        keys.push(normalize_key(p, host)?);
    }
    (!keys.is_empty()).then_some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    const MAC: KeyHost = KeyHost { windows: false };

    #[test]
    fn combos() {
        assert_eq!(
            parse_combo("Cmd+Shift+T", MAC),
            Some(vec!["cmd".into(), "shift".into(), "t".into()])
        );
        assert_eq!(parse_combo("cmd++", MAC), Some(vec!["cmd".into(), "+".into()]));
        assert_eq!(parse_combo("+", MAC), None);
        assert_eq!(parse_combo("ctrl+nope", MAC), None);
        assert_eq!(normalize_key("delete", MAC).as_deref(), Some("delete"));
        assert_eq!(
            normalize_key("delete", KeyHost { windows: true }).as_deref(),
            Some("forwarddelete")
        );
        assert_eq!(normalize_key("⌘", MAC).as_deref(), Some("cmd"));
    }
}
