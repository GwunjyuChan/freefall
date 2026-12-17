//! The macOS backends: ScreenCaptureKit capture ([`sck`]), CGEvent input
//! ([`input`]), the listen-only input tap ([`tap`]), the Accessibility API
//! ([`axui`]), process identity ([`proc`]) and the keyboard layout
//! ([`layout`]).

pub mod axui;
pub mod input;
pub mod layout;
pub mod proc;
pub mod sck;
pub mod tap;

use freefall_client_core::backend::{Accessibility, AxAction, Backends, Input};
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::{AxElement, Mode};
use objc2_core_graphics::{CGPreflightPostEventAccess, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};

use crate::Real;
use crate::ax::MacAx;
use crate::monitor::ChannelMonitor;
use crate::target;

pub fn build(mode: Mode, private: Option<&str>) -> Result<Real, String> {
    let layout = if mode.posts_nothing() {
        None
    } else {
        Some(layout::current())
    };
    build_with_layout(mode, private, layout)
}

/// [`build`] with the keyboard layout read beforehand: Text Input Sources
/// must be read on the main thread, and an app builds its backends on the
/// session's thread.
pub fn build_with_layout(
    mode: Mode,
    private: Option<&str>,
    layout: Option<crate::keys::Layout>,
) -> Result<Real, String> {
    if !CGPreflightScreenCaptureAccess() {
        // Shows the system prompt the first time; the permission applies on the next start.
        CGRequestScreenCaptureAccess();
        return Err(
            "Screen Recording is not allowed for this app: System Settings > Privacy & Security > Screen Recording"
                .into(),
        );
    }
    let probe = proc::DarwinProbe;
    let target = match private {
        Some(name) => {
            let content = sck::shareable()?;
            Some(target::resolve(name, &sck::candidates(&content, &probe))?)
        }
        None => None,
    };
    let ax: Box<dyn Accessibility> = match target {
        Some(_) if !axui::trusted() => {
            return Err(
                "Private mode reads the app's elements and needs Accessibility: System Settings > Privacy & Security > Accessibility".into(),
            );
        }
        Some(_) => Box::new(MacAx::new(axui::AxuiSource, Box::new(proc::DarwinProbe))),
        None => Box::new(NoAccessibility),
    };
    let input: Box<dyn Input> = if mode.posts_nothing() {
        Box::new(NoInput)
    } else if !CGPreflightPostEventAccess() {
        return Err(format!(
            "{} mode posts input and needs Accessibility: System Settings > Privacy & Security > Accessibility",
            mode.as_str()
        ));
    } else {
        Box::new(input::MacInput::new(layout.unwrap_or_default()))
    };
    let (monitor, tx) = ChannelMonitor::new();
    let monitor = tap::start(tx).ok().map(|_| monitor);
    Ok(Real {
        backends: Backends {
            capture: Box::new(sck::SckCapture::new(target)),
            ax,
            input,
            probe: Box::new(proc::DarwinProbe),
        },
        target,
        monitor,
    })
}

/// Full screen: no target, so no app's tree is ever read.
struct NoAccessibility;

impl Accessibility for NoAccessibility {
    fn tree(&mut self, _t: TargetBinding, _r: [f64; 4], _f: [u32; 2]) -> Result<Vec<AxNode>, String> {
        Ok(Vec::new())
    }
    fn act(&mut self, _t: TargetBinding, _e: &AxElement, _a: &AxAction) -> Result<&'static str, String> {
        Err("no_target_app".into())
    }
}

/// Dry-run and Guide: nothing is posted.
struct NoInput;

impl Input for NoInput {
    fn name(&self) -> &'static str {
        "cgevent"
    }
    fn post(&mut self, _e: &[PlannedEvent], _m: Mode, _t: Option<TargetBinding>) -> Result<&'static str, String> {
        Err("bad_command: this mode posts nothing".into())
    }
}
