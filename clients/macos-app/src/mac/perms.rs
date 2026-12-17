//! Read and request the macOS permissions in [`crate::permissions`].

use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};

use super::mic;
use crate::permissions::{Granted, Permission};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

pub fn read() -> Granted {
    // SAFETY: the preflight calls take no arguments and never prompt.
    unsafe {
        Granted {
            screen: CGPreflightScreenCaptureAccess(),
            microphone: mic::granted(),
            accessibility: freefall_macos::mac::axui::trusted(),
            input: CGPreflightListenEventAccess(),
        }
    }
}

/// Ask for one permission: macOS's own prompt where it still shows one,
/// else the System Settings pane where the user turns it on.
pub fn request(p: Permission) {
    let prompted = match p {
        Permission::Microphone => mic::request(),
        // These prompt only the first time; the pane opens either way.
        Permission::ScreenRecording => {
            // SAFETY: no arguments.
            unsafe { CGRequestScreenCaptureAccess() };
            false
        }
        Permission::InputMonitoring => {
            // SAFETY: no arguments.
            unsafe { CGRequestListenEventAccess() };
            false
        }
        Permission::Accessibility => false,
    };
    if !prompted {
        open(p.settings_url());
    }
}

pub fn open(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}
