//! The Freefall macOS app in Rust (Rustfall M6): a menu-bar app on the
//! `freefall-macos` client core. It starts the bundled Rustfall brain,
//! keeps one session open, and offers any model (local servers with their
//! own addresses, or cloud APIs), an English/中文 switch that applies at
//! once, push to talk on a global shortcut, an overlay that shows what the
//! agent hears and does, and a guide to the macOS permissions.
//!
//! Everything but the AppKit shell (`mac`) is pure and tested on any OS:
//! settings ([`settings`]), the two languages ([`i18n`]), the brain launch
//! ([`brain`]), the session thread ([`worker`]), push-to-talk audio
//! ([`voice`]), shortcuts ([`shortcut`]), permissions ([`permissions`]) and
//! the app state with its menu and overlay ([`app`]).

pub mod app;
pub mod brain;
pub mod form;
pub mod i18n;
pub mod keystore;
pub mod permissions;
pub mod settings;
pub mod shortcut;
pub mod voice;
pub mod worker;

#[cfg(target_os = "macos")]
pub mod mac;
