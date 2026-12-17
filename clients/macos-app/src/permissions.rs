//! The macOS permissions Freefall asks for, which ones the current settings
//! need, and where in System Settings each one is. Pure: `mac::perms` reads
//! and requests them.

use crate::i18n::Text;
use crate::settings::{AppMode, Settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    /// To see the screen (or the one shared app).
    ScreenRecording,
    /// To hear push to talk.
    Microphone,
    /// To read the shared app's controls and to act.
    Accessibility,
    /// To notice the user's own input (take over, Esc twice to stop).
    InputMonitoring,
}

impl Permission {
    pub const ALL: [Permission; 4] = [
        Permission::ScreenRecording,
        Permission::Microphone,
        Permission::Accessibility,
        Permission::InputMonitoring,
    ];

    pub fn name(self) -> Text {
        match self {
            Permission::ScreenRecording => Text::PermScreen,
            Permission::Microphone => Text::PermMic,
            Permission::Accessibility => Text::PermAccessibility,
            Permission::InputMonitoring => Text::PermInput,
        }
    }

    pub fn why(self) -> Text {
        match self {
            Permission::ScreenRecording => Text::PermScreenWhy,
            Permission::Microphone => Text::PermMicWhy,
            Permission::Accessibility => Text::PermAccessibilityWhy,
            Permission::InputMonitoring => Text::PermInputWhy,
        }
    }

    /// The pane in System Settings > Privacy & Security.
    pub fn settings_url(self) -> &'static str {
        match self {
            Permission::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            Permission::Microphone => "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
            Permission::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Permission::InputMonitoring => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
            }
        }
    }
}

/// What the settings need. Dry run and Guide only look and listen; acting
/// (Background) also needs Accessibility and the input monitor, and a
/// shared app needs Accessibility for its element table.
pub fn needed(s: &Settings) -> Vec<Permission> {
    let mode = s.effective_mode();
    let acting = !matches!(mode, AppMode::DryRun | AppMode::Guide);
    let private = !s.private_app.trim().is_empty();
    Permission::ALL
        .into_iter()
        .filter(|p| match p {
            Permission::ScreenRecording | Permission::Microphone => true,
            Permission::Accessibility => acting || private,
            Permission::InputMonitoring => acting,
        })
        .collect()
}

/// Whether each permission is granted, as last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Granted {
    pub screen: bool,
    pub microphone: bool,
    pub accessibility: bool,
    pub input: bool,
}

impl Granted {
    pub fn all() -> Granted {
        Granted {
            screen: true,
            microphone: true,
            accessibility: true,
            input: true,
        }
    }

    pub fn has(&self, p: Permission) -> bool {
        match p {
            Permission::ScreenRecording => self.screen,
            Permission::Microphone => self.microphone,
            Permission::Accessibility => self.accessibility,
            Permission::InputMonitoring => self.input,
        }
    }

    /// Needed and not granted, in the order the guide asks for them.
    pub fn missing(&self, s: &Settings) -> Vec<Permission> {
        needed(s).into_iter().filter(|p| !self.has(*p)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acting_needs_more_than_looking() {
        let mut s = Settings::default();
        assert_eq!(needed(&s), vec![Permission::ScreenRecording, Permission::Microphone]);
        s.private_app = "TextEdit".into();
        assert_eq!(
            needed(&s),
            vec![
                Permission::ScreenRecording,
                Permission::Microphone,
                Permission::Accessibility
            ]
        );
        s.mode = AppMode::Background;
        assert_eq!(needed(&s), Permission::ALL.to_vec());
        let g = Granted {
            screen: true,
            accessibility: true,
            ..Default::default()
        };
        assert_eq!(g.missing(&s), vec![Permission::Microphone, Permission::InputMonitoring]);
        assert!(Granted::all().missing(&s).is_empty());
        for p in Permission::ALL {
            assert!(p.settings_url().starts_with("x-apple.systempreferences:"));
        }
    }
}
