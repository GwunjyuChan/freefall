//! Key names (the brain's `press` grammar) to macOS virtual key codes and
//! CGEventFlags. Pure, so it is tested on any OS.
//!
//! Virtual key codes are key positions, not letters: on AZERTY code 0 is "q",
//! so a character key goes through the user's keyboard layout first
//! ([`Layout`], filled from UCKeyTranslate on macOS) and only falls back to
//! the ANSI position when the layout has no key for it. Named keys (return,
//! arrows, F-keys, modifiers) keep fixed codes. Mirrors the Swift app's
//! `Keys` and `KeyboardLayout`.

use std::collections::HashMap;

/// A virtual key code and the modifier flags its layer needs (Shift or
/// Option for punctuation on ISO layouts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub code: u16,
    pub flags: u64,
}

/// CGEventFlags raw values.
pub mod flag {
    pub const ALPHA_SHIFT: u64 = 0x0001_0000;
    pub const SHIFT: u64 = 0x0002_0000;
    pub const CONTROL: u64 = 0x0004_0000;
    pub const OPTION: u64 = 0x0008_0000;
    pub const COMMAND: u64 = 0x0010_0000;
    pub const FN: u64 = 0x0080_0000;
    /// The device-independent modifier bits the input tap compares.
    pub const MODIFIERS: u64 = ALPHA_SHIFT | SHIFT | CONTROL | OPTION | COMMAND | FN;
}

/// ANSI positions (the Swift app's `Keys.codes`).
const CODES: &[(&str, u16)] = &[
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

const ALIASES: &[(&str, &str)] = &[
    ("command", "cmd"),
    ("meta", "cmd"),
    ("super", "cmd"),
    ("win", "cmd"),
    ("alt", "option"),
    ("opt", "option"),
    ("ctrl", "control"),
    ("ctl", "control"),
    ("enter", "return"),
    ("ret", "return"),
    ("esc", "escape"),
    ("backspace", "delete"),
    ("bksp", "delete"),
    ("del", "forwarddelete"),
    ("pgup", "pageup"),
    ("pgdn", "pagedown"),
    ("insert", "help"),
];

pub const ESCAPE: u16 = 53;

/// The flag a modifier key sets while it is down, None for other keys.
pub fn modifier_flag(key: &str) -> Option<u64> {
    match canonical(key).as_str() {
        "shift" | "rightshift" => Some(flag::SHIFT),
        "control" | "rightcontrol" => Some(flag::CONTROL),
        "option" | "rightoption" => Some(flag::OPTION),
        "cmd" | "rightcmd" => Some(flag::COMMAND),
        "fn" => Some(flag::FN),
        _ => None,
    }
}

fn canonical(key: &str) -> String {
    let k = key.trim().to_lowercase();
    ALIASES
        .iter()
        .find(|(a, _)| *a == k)
        .map(|(_, c)| c.to_string())
        .unwrap_or(k)
}

fn ansi(key: &str) -> Option<u16> {
    CODES.iter().find(|(n, _)| *n == key).map(|(_, c)| *c)
}

/// The ANSI key code of a key name or alias ("space", "k", "esc"), any case.
pub fn code_of(key: &str) -> Option<u16> {
    ansi(&canonical(key))
}

/// The key name of an ANSI key code ("space", "k"), the first name listed.
pub fn name_of(code: u16) -> Option<&'static str> {
    CODES.iter().find(|(_, c)| *c == code).map(|(n, _)| *n)
}

/// Character to stroke on the user's layout (lowercase keys). Empty means
/// "ANSI positions only".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub table: HashMap<String, Stroke>,
}

impl Layout {
    /// Build the table the way the Swift app does: main keys (codes 0..=50,
    /// 93, 94) across the plain, Shift, Option and Shift+Option layers come
    /// before keypad and extended codes, so a keypad key never shadows
    /// shifted punctuation. `probe(code, layer)` is the character one key
    /// types on a layer (0 plain, 1 Shift, 2 Option, 3 both), or None.
    pub fn build(probe: &dyn Fn(u16, u8) -> Option<String>) -> Layout {
        let layers = [
            (0u8, 0u64),
            (1, flag::SHIFT),
            (2, flag::OPTION),
            (3, flag::SHIFT | flag::OPTION),
        ];
        let main: Vec<u16> = (0..=50).chain([93, 94]).collect();
        let aux: Vec<u16> = (65..128).collect();
        let mut table = HashMap::new();
        for codes in [main, aux] {
            for (layer, flags) in layers {
                for &code in &codes {
                    let Some(s) = probe(code, layer).map(|s| s.to_lowercase()) else {
                        continue;
                    };
                    let mut chars = s.chars();
                    let (Some(c), None) = (chars.next(), chars.next()) else {
                        continue;
                    };
                    if (c as u32) < 0x20 || c == '\u{7f}' {
                        continue;
                    }
                    table.entry(s).or_insert(Stroke { code, flags });
                }
            }
        }
        Layout { table }
    }

    /// Fill in keys `self` lacks from `other` (an ASCII-capable layout under
    /// a Cyrillic one, so `cmd+c` still resolves).
    pub fn merged(mut self, other: &Layout) -> Layout {
        for (k, v) in &other.table {
            self.table.entry(k.clone()).or_insert(*v);
        }
        self
    }

    /// A grammar key name to its stroke: one character goes through the
    /// layout (then ANSI), named keys keep their fixed codes.
    pub fn stroke(&self, key: &str) -> Result<Stroke, String> {
        let k = canonical(key);
        if k.chars().count() == 1 {
            if let Some(s) = self.table.get(&k) {
                return Ok(*s);
            }
        }
        ansi(&k)
            .map(|code| Stroke { code, flags: 0 })
            .ok_or(format!("unsupported macOS key: {key}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_aliases_and_ansi_fallback() {
        let l = Layout::default();
        assert_eq!(l.stroke("Return"), Ok(Stroke { code: 36, flags: 0 }));
        assert_eq!(l.stroke("enter").unwrap().code, 36);
        assert_eq!(l.stroke("backspace").unwrap().code, 51, "delete is backspace");
        assert_eq!(l.stroke("esc").unwrap().code, ESCAPE);
        assert_eq!(l.stroke("ctrl").unwrap().code, 59);
        assert_eq!(l.stroke("win").unwrap().code, 55);
        assert_eq!(l.stroke("f12").unwrap().code, 111);
        assert_eq!(l.stroke("a").unwrap().code, 0);
        assert!(l.stroke("f13").is_err());
        assert!(l.stroke("hyper").is_err());
        assert_eq!(modifier_flag("ctrl"), Some(flag::CONTROL));
        assert_eq!(modifier_flag("rightcmd"), Some(flag::COMMAND));
        assert_eq!(modifier_flag("a"), None);
    }

    #[test]
    fn characters_follow_the_layout() {
        // AZERTY: code 0 types "q", code 12 types "a"; "=" is code 44 plain
        // and "/" needs Shift on code 47.
        let azerty = |code: u16, layer: u8| -> Option<String> {
            match (code, layer) {
                (0, 0) => Some("q".into()),
                (12, 0) => Some("a".into()),
                (44, 0) => Some("=".into()),
                (47, 1) => Some("/".into()),
                (81, 0) => Some("=".into()), // keypad "=" must not win
                (5, 0) => Some("\u{1b}".into()),
                _ => None,
            }
        };
        let l = Layout::build(&azerty);
        assert_eq!(l.stroke("a"), Ok(Stroke { code: 12, flags: 0 }));
        assert_eq!(l.stroke("q").unwrap().code, 0);
        assert_eq!(l.stroke("=").unwrap().code, 44);
        assert_eq!(
            l.stroke("/"),
            Ok(Stroke {
                code: 47,
                flags: flag::SHIFT
            })
        );
        assert!(!l.table.contains_key("\u{1b}"), "control characters are skipped");
        // A key the layout lacks falls back to the ANSI position.
        assert_eq!(l.stroke("z").unwrap().code, 6);
        let cyrillic = Layout::build(&|code, layer| (code == 8 && layer == 0).then(|| "с".into()));
        let merged = cyrillic.merged(&l);
        assert_eq!(merged.stroke("с").unwrap().code, 8);
        assert_eq!(merged.stroke("a").unwrap().code, 12);
    }
}
