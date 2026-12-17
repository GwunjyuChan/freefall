//! Freefall client for macOS, in Rust (the core of the planned Rust app;
//! the shipping app is still Swift, `app/`).
//!
//! The session, protocol, safety and privacy rules come from
//! `freefall-client-core`. This crate adds the macOS backends (`mac`,
//! macOS 14+):
//!
//! - Capture with ScreenCaptureKit: full screen leaves Freefall's own windows
//!   out; Private mode filters to the bound app instance (pid plus kernel
//!   start time) and masks the frame to its windows, failing closed.
//! - Input with CGEvent, tagged so the input tap ignores it: background mode
//!   posts to the target process only (the pointer does not move), drive
//!   mode to the HID stream.
//! - Esc twice and user takeover from a listen-only CGEventTap.
//! - The target's elements from the Accessibility API; password fields are
//!   never listed nor read.
//!
//! `platform: "macos"` in session.create comes from the client name (core
//! `platform_of`). Everything OS-specific is behind `cfg(target_os =
//! "macos")`; the rules (key codes and layouts, event planning, the tap's
//! event mapping, windows, pixels, the accessibility walk) are pure and
//! tested on any OS.

pub mod ax;
pub mod events;
pub mod keys;
pub mod monitor;
pub mod pixels;
pub mod target;
pub mod windows;

#[cfg(target_os = "macos")]
pub mod mac;

use freefall_client_core::backend::Backends;
use freefall_client_core::fakes;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};
use freefall_client_core::session::UserMonitor;

use crate::monitor::ChannelMonitor;

pub const CLIENT_NAME: &str = "freefall-macos/0.1";

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name} (Private mode)"),
        None => "your full screen (display 1)".into(),
    };
    format!(
        "Freefall is sharing {what} with the brain at {} until this run ends. \
         Press Esc twice to stop everything.",
        a.brain
    )
}

/// The real backends for one run, with the app instance `--private` resolved
/// to and the user-input monitor (None when the input tap could not start).
pub struct Real {
    pub backends: Backends,
    pub target: Option<TargetBinding>,
    pub monitor: Option<ChannelMonitor>,
}

/// Acting modes need a way for the user to stop the agent.
pub fn require_monitor(mode: Mode, monitor: Option<ChannelMonitor>) -> Result<ChannelMonitor, String> {
    match monitor {
        Some(m) => Ok(m),
        None if mode.posts_nothing() => Ok(ChannelMonitor::idle()),
        None => Err(format!(
            "{} mode needs a way to stop the agent (Esc twice through the input tap: grant Accessibility or Input Monitoring), and none is available",
            mode.as_str()
        )),
    }
}

/// Run against the brain with the real macOS backends.
pub fn run_real(a: &Args, output: impl FnMut(String)) -> Result<(), String> {
    let real = real_backends(a.mode, a.private.as_deref())?;
    let monitor = require_monitor(a.mode, real.monitor)?;
    let hooks = RunHooks {
        // Unused without --private (full screen binds nothing).
        target: real.target.unwrap_or(FAKE_TARGET),
        user_events: user_monitor(monitor),
    };
    runner::run_with_output(CLIENT_NAME, a, real.backends, hooks, output)
}

/// The core's `UserMonitor`: the session polls it between brain messages and
/// before every command.
pub fn user_monitor(mut monitor: ChannelMonitor) -> UserMonitor {
    Box::new(move || monitor.drain())
}

/// The binary: `--fake` runs the fake backends on any OS; otherwise the real
/// macOS backends (macOS only).
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match runner::parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let print = |line: String| println!("{line}");
    let result = if a.fake {
        let backends = fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0;
        runner::run_with_output(CLIENT_NAME, &a, backends, RunHooks::fake(), print)
    } else {
        eprintln!("{}", disclosure(&a));
        run_real(&a, print)
    };
    runner::exit_code(result)
}

/// The macOS backends for this session.
pub fn real_backends(mode: Mode, private: Option<&str>) -> Result<Real, String> {
    #[cfg(target_os = "macos")]
    {
        mac::build(mode, private)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (mode, private);
        Err("the real macOS backends run on macOS only; use --fake here".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::protocol::platform_of;

    #[test]
    fn disclosure_platform_and_the_stop_monitor_rule() {
        let full = runner::parse_args(&["--fake".to_string()]).unwrap();
        assert!(disclosure(&full).contains("full screen") && disclosure(&full).contains("Esc twice"));
        let private = runner::parse_args(&["--private".to_string(), "TextEdit".to_string()]).unwrap();
        assert!(disclosure(&private).contains("only the windows of TextEdit"));
        assert_eq!(platform_of(CLIENT_NAME), Some("macos"));
        assert!(require_monitor(Mode::DryRun, None).is_ok());
        assert!(require_monitor(Mode::Guide, None).is_ok());
        assert!(
            require_monitor(Mode::Background, None)
                .unwrap_err()
                .contains("stop the agent")
        );
        assert!(require_monitor(Mode::Background, Some(ChannelMonitor::new().0)).is_ok());
        let (m, tx) = ChannelMonitor::new();
        let mut poll = user_monitor(m);
        tx.send(monitor::Signal::Stop).unwrap();
        assert_eq!(poll().len(), 2, "a stop reaches the session as Esc twice");
        assert!(poll().is_empty());
        #[cfg(not(target_os = "macos"))]
        assert!(real_backends(Mode::DryRun, None).err().unwrap().contains("macOS only"));
    }

    #[test]
    fn a_fake_run_reports_the_macos_platform() {
        let a = runner::parse_args(&["--fake".to_string(), "--private".to_string(), "x".to_string()]).unwrap();
        assert!(a.fake && a.private.is_some());
        assert!(!fakes::backends(Some(FAKE_TARGET)).0.capture.displays().is_empty());
    }
}
