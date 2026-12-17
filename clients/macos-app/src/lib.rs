//! The Freefall macOS app in Rust (Rustfall M6a): a menu-bar app on the
//! `freefall-macos` client core. It starts the bundled Rustfall brain,
//! keeps one session open, and offers any model (local servers with their
//! own addresses, or cloud APIs) and an English/中文 switch that applies at
//! once.
//!
//! Everything but the AppKit shell (`mac`) is pure and tested on any OS:
//! settings ([`settings`]), the two languages ([`i18n`]), the brain launch
//! ([`brain`]), the session thread ([`worker`]) and the app state with its
//! menu ([`app`]).

pub mod app;
pub mod brain;
pub mod i18n;
pub mod settings;
pub mod worker;

#[cfg(target_os = "macos")]
pub mod mac;
