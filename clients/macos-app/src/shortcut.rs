//! Global shortcuts: hold one to talk, press another to type a task. Pure:
//! defaults, display, parsing and the check for shortcuts macOS keeps for
//! itself, as in the Swift app's `Shortcuts.swift`. `mac::hotkey` registers
//! them (Carbon hot keys: no permission needed, the key does not reach the
//! app in front).

use freefall_macos::keys;

/// Modifier bits (our own, stable in settings files).
pub mod m {
    pub const CONTROL: u8 = 1;
    pub const OPTION: u8 = 2;
    pub const SHIFT: u8 = 4;
    pub const COMMAND: u8 = 8;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub key: u16,
    pub mods: u8,
}

const SPACE: u16 = 49;

/// Hold ⌃Space to talk (the Swift app's default since 0.1).
pub const TALK: Shortcut = Shortcut {
    key: SPACE,
    mods: m::CONTROL,
};
/// Hold ⌃⇧Space to talk where macOS switches input sources on ⌃Space.
pub const TALK_FALLBACK: Shortcut = Shortcut {
    key: SPACE,
    mods: m::CONTROL | m::SHIFT,
};
/// Press ⇧⌘Space to type a task from any app.
pub const OPEN_BOX: Shortcut = Shortcut {
    key: SPACE,
    mods: m::SHIFT | m::COMMAND,
};

const ORDER: [(u8, &str, &str); 4] = [
    (m::CONTROL, "⌃", "ctrl"),
    (m::OPTION, "⌥", "option"),
    (m::SHIFT, "⇧", "shift"),
    (m::COMMAND, "⌘", "cmd"),
];

impl Shortcut {
    /// "ctrl+shift+space", "cmd+k". None when a key is unknown or there is
    /// not exactly one non-modifier key.
    pub fn parse(combo: &str) -> Option<Shortcut> {
        let mut mods = 0u8;
        let mut key = None;
        for part in combo.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            let bit = match part.as_str() {
                "ctrl" | "control" => m::CONTROL,
                "alt" | "opt" | "option" => m::OPTION,
                "shift" => m::SHIFT,
                "cmd" | "command" => m::COMMAND,
                _ => 0,
            };
            if bit != 0 {
                mods |= bit;
                continue;
            }
            if key.is_some() || keys::modifier_flag(&part).is_some() {
                return None;
            }
            key = Some(keys::code_of(&part)?);
        }
        Some(Shortcut { key: key?, mods })
    }

    /// The form `parse` reads, for the settings file.
    pub fn combo(self) -> String {
        let mut parts: Vec<&str> = ORDER.iter().filter(|o| self.mods & o.0 != 0).map(|o| o.2).collect();
        parts.push(keys::name_of(self.key).unwrap_or("space"));
        parts.join("+")
    }

    /// "⌃Space", "⇧⌘K".
    pub fn display(self) -> String {
        let mods: String = ORDER.iter().filter(|o| self.mods & o.0 != 0).map(|o| o.1).collect();
        let name = match keys::name_of(self.key) {
            Some("space") => "Space".to_string(),
            Some("return") => "Return".to_string(),
            Some("tab") => "Tab".to_string(),
            Some(n) if n.len() <= 3 => n.to_uppercase(),
            Some(n) => n.to_string(),
            None => format!("Key {}", self.key),
        };
        mods + &name
    }

    /// Carbon `RegisterEventHotKey` modifier bits.
    pub fn carbon_mods(self) -> u32 {
        let mut c = 0;
        if self.mods & m::COMMAND != 0 {
            c |= 0x0100;
        }
        if self.mods & m::SHIFT != 0 {
            c |= 0x0200;
        }
        if self.mods & m::OPTION != 0 {
            c |= 0x0800;
        }
        if self.mods & m::CONTROL != 0 {
            c |= 0x1000;
        }
        c
    }

    /// From CGEventFlags / NSEvent modifier bits.
    pub fn mods_from_flags(flags: u64) -> u8 {
        let mut out = 0;
        for (flag, bit) in [
            (keys::flag::CONTROL, m::CONTROL),
            (keys::flag::OPTION, m::OPTION),
            (keys::flag::SHIFT, m::SHIFT),
            (keys::flag::COMMAND, m::COMMAND),
        ] {
            if flags & flag != 0 {
                out |= bit;
            }
        }
        out
    }
}

/// What macOS holds on this Mac. With more than one keyboard input source,
/// macOS switches the source on ⌃Space (and ⌃⌥Space), which is also the
/// talk shortcut: holding it then changes the layout instead of talking.
///
/// `pref(keypath)` reads one value from the user's preferences, as
/// `plutil -extract KEYPATH raw` prints it: `symbolichotkeys:` keys come from
/// `com.apple.symbolichotkeys`, `hitoolbox:` keys from `com.apple.HIToolbox`.
pub fn system_holds(s: Shortcut, pref: &dyn Fn(&str) -> Option<String>) -> bool {
    keyboard_sources(pref) > 1 && input_source_shortcuts(pref).contains(&s)
}

/// The enabled input-source shortcuts (60 = previous source, 61 = next). A
/// Mac that never changed them has no entry: the macOS defaults apply.
pub fn input_source_shortcuts(pref: &dyn Fn(&str) -> Option<String>) -> Vec<Shortcut> {
    let defaults = [
        ("60", TALK),
        (
            "61",
            Shortcut {
                key: SPACE,
                mods: m::CONTROL | m::OPTION,
            },
        ),
    ];
    let mut out = Vec::new();
    for (id, default) in defaults {
        let base = format!("symbolichotkeys:AppleSymbolicHotKeys.{id}");
        let Some(enabled) = pref(&format!("{base}.enabled")) else {
            out.push(default);
            continue;
        };
        if !matches!(enabled.trim(), "1" | "true" | "YES") {
            continue;
        }
        let key = pref(&format!("{base}.value.parameters.1")).and_then(|v| v.trim().parse::<u16>().ok());
        let flags = pref(&format!("{base}.value.parameters.2")).and_then(|v| v.trim().parse::<u64>().ok());
        match (key, flags) {
            (Some(key), Some(flags)) => out.push(Shortcut {
                key,
                mods: Shortcut::mods_from_flags(flags),
            }),
            _ => out.push(default),
        }
    }
    out
}

/// Keyboard layouts and input methods among `AppleEnabledInputSources`; the
/// emoji palette and press-and-hold do not count.
pub fn keyboard_sources(pref: &dyn Fn(&str) -> Option<String>) -> usize {
    (0..64)
        .map_while(|i| pref(&format!("hitoolbox:AppleEnabledInputSources.{i}.InputSourceKind")))
        .filter(|kind| kind.trim() != "Non Keyboard Input Method")
        .count()
}

/// The talk shortcut for a user who never picked one: ⌃Space, or ⌃⇧Space
/// when macOS holds ⌃Space on this Mac.
pub fn default_talk(pref: &dyn Fn(&str) -> Option<String>) -> Shortcut {
    if system_holds(TALK, pref) { TALK_FALLBACK } else { TALK }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn prefs(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn parse_display_and_carbon_bits() {
        assert_eq!(Shortcut::parse("ctrl+space"), Some(TALK));
        assert_eq!(Shortcut::parse("Control + Shift + Space"), Some(TALK_FALLBACK));
        assert_eq!(Shortcut::parse("shift+cmd+space"), Some(OPEN_BOX));
        assert_eq!(Shortcut::parse("ctrl"), None, "no key");
        assert_eq!(Shortcut::parse("ctrl+a+b"), None, "two keys");
        assert_eq!(Shortcut::parse("ctrl+nosuchkey"), None);
        assert_eq!(TALK.display(), "⌃Space");
        assert_eq!(TALK_FALLBACK.display(), "⌃⇧Space");
        assert_eq!(OPEN_BOX.display(), "⇧⌘Space");
        assert_eq!(Shortcut::parse("option+cmd+k").unwrap().display(), "⌥⌘K");
        assert_eq!(Shortcut::parse("ctrl+f5").unwrap().display(), "⌃F5");
        for s in [TALK, TALK_FALLBACK, OPEN_BOX] {
            assert_eq!(Shortcut::parse(&s.combo()), Some(s));
        }
        assert_eq!(TALK.carbon_mods(), 0x1000);
        assert_eq!(OPEN_BOX.carbon_mods(), 0x0300);
        assert_eq!(
            Shortcut::mods_from_flags(0x0004_0000 | 0x0002_0000),
            m::CONTROL | m::SHIFT
        );
    }

    #[test]
    fn ctrl_space_moves_to_ctrl_shift_space_where_macos_holds_it() {
        // One layout: ⌃Space is free.
        let one = prefs(&[(
            "hitoolbox:AppleEnabledInputSources.0.InputSourceKind",
            "Keyboard Layout",
        )]);
        assert_eq!(default_talk(&one), TALK);
        // Two keyboard sources (ABC + Pinyin) and the macOS defaults.
        let two = prefs(&[
            (
                "hitoolbox:AppleEnabledInputSources.0.InputSourceKind",
                "Keyboard Layout",
            ),
            ("hitoolbox:AppleEnabledInputSources.1.InputSourceKind", "Input Mode"),
            (
                "hitoolbox:AppleEnabledInputSources.2.InputSourceKind",
                "Non Keyboard Input Method",
            ),
        ]);
        assert_eq!(keyboard_sources(&two), 2);
        assert_eq!(default_talk(&two), TALK_FALLBACK);
        // The user turned the input-source shortcut off.
        let off = prefs(&[
            (
                "hitoolbox:AppleEnabledInputSources.0.InputSourceKind",
                "Keyboard Layout",
            ),
            ("hitoolbox:AppleEnabledInputSources.1.InputSourceKind", "Input Mode"),
            ("symbolichotkeys:AppleSymbolicHotKeys.60.enabled", "0"),
            ("symbolichotkeys:AppleSymbolicHotKeys.61.enabled", "false"),
        ]);
        assert_eq!(default_talk(&off), TALK);
        // ... or moved it to ⌥Space (flags 0x80000).
        let moved = prefs(&[
            (
                "hitoolbox:AppleEnabledInputSources.0.InputSourceKind",
                "Keyboard Layout",
            ),
            ("hitoolbox:AppleEnabledInputSources.1.InputSourceKind", "Input Mode"),
            ("symbolichotkeys:AppleSymbolicHotKeys.60.enabled", "1"),
            ("symbolichotkeys:AppleSymbolicHotKeys.60.value.parameters.1", "49"),
            ("symbolichotkeys:AppleSymbolicHotKeys.60.value.parameters.2", "524288"),
        ]);
        assert_eq!(default_talk(&moved), TALK);
        assert!(system_holds(Shortcut::parse("option+space").unwrap(), &moved));
    }
}
