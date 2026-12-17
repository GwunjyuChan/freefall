//! The Accessibility API (AXUIElement) as the walk's [`Source`]. Every call
//! fails soft: a missing attribute is None, so a slow or odd app yields a
//! smaller tree, never an error in the middle of a walk.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType, CGPoint, CGSize};

use crate::ax::{Info, Source};

type El = CFRetained<AXUIElement>;

fn ok(e: AXError) -> bool {
    e == AXError::Success
}

fn copy(el: &AXUIElement, name: &str) -> Option<CFRetained<CFType>> {
    let attr = CFString::from_str(name);
    let mut out: *const CFType = std::ptr::null();
    // SAFETY: `out` is a valid place for the copied value.
    let err = unsafe { el.copy_attribute_value(&attr, NonNull::from(&mut out)) };
    if !ok(err) {
        return None;
    }
    // SAFETY: a successful copy hands over a +1 reference (or null).
    NonNull::new(out as *mut CFType).map(|p| unsafe { CFRetained::from_raw(p) })
}

fn string(el: &AXUIElement, name: &str) -> String {
    copy(el, name)
        .and_then(|v| v.downcast::<CFString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn boolean(el: &AXUIElement, name: &str) -> Option<bool> {
    copy(el, name)
        .and_then(|v| v.downcast::<CFBoolean>().ok())
        .map(|b| b.as_bool())
}

fn element(el: &AXUIElement, name: &str) -> Option<El> {
    copy(el, name).and_then(|v| v.downcast::<AXUIElement>().ok())
}

fn elements(el: &AXUIElement, name: &str) -> Vec<El> {
    let Some(arr) = copy(el, name).and_then(|v| v.downcast::<CFArray>().ok()) else {
        return Vec::new();
    };
    // SAFETY: an AX array holds CF objects; each is checked before use.
    let arr: &CFArray<CFType> = unsafe { arr.cast_unchecked() };
    arr.iter().filter_map(|v| v.downcast::<AXUIElement>().ok()).collect()
}

fn ax_value<T: Default>(el: &AXUIElement, name: &str, kind: AXValueType) -> Option<T> {
    let v = copy(el, name)?.downcast::<AXValue>().ok()?;
    let mut out = T::default();
    // SAFETY: `kind` names the type of `out` (CGPoint or CGSize).
    let done = unsafe { v.value(kind, NonNull::from(&mut out).cast::<c_void>()) };
    done.then_some(out)
}

fn frame(el: &AXUIElement) -> Option<[f64; 4]> {
    let p: CGPoint = ax_value(el, "AXPosition", AXValueType::CGPoint)?;
    let s: CGSize = ax_value(el, "AXSize", AXValueType::CGSize)?;
    Some([p.x, p.y, s.width, s.height])
}

fn pid_of(el: &AXUIElement) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    // SAFETY: `pid` is a valid place for the result.
    let err = unsafe { el.pid(NonNull::from(&mut pid)) };
    ok(err).then(|| u32::try_from(pid).ok()).flatten()
}

fn same(a: &AXUIElement, b: &AXUIElement) -> bool {
    let (a, b): (&CFType, &CFType) = (a, b);
    a == b
}

pub struct AxuiSource;

impl Source for AxuiSource {
    type El = El;

    fn app(&mut self, pid: u32) -> Option<El> {
        let pid = i32::try_from(pid).ok()?;
        // SAFETY: creating an element for a pid has no other requirement.
        let app = unsafe { AXUIElement::new_application(pid) };
        // SAFETY: plain setter; a slow app answers within a second or not at all.
        let _ = unsafe { app.set_messaging_timeout(1.0) };
        Some(app)
    }

    /// AXWindows can come back empty (windows on another Space), so the main
    /// and focused windows and window children are added.
    fn windows(&mut self, app: &El) -> Vec<El> {
        let mut out = elements(app, "AXWindows");
        let extra = [element(app, "AXMainWindow"), element(app, "AXFocusedWindow")];
        let children = elements(app, "AXChildren")
            .into_iter()
            .filter(|c| string(c, "AXRole") == "AXWindow");
        for w in extra.into_iter().flatten().chain(children) {
            if !out.iter().any(|o| same(o, &w)) {
                out.push(w);
            }
        }
        out
    }

    fn info(&mut self, el: &El) -> Option<Info> {
        let role = string(el, "AXRole");
        if role.is_empty() {
            return None;
        }
        Some(Info {
            role,
            subrole: string(el, "AXSubrole"),
            title: string(el, "AXTitle"),
            description: string(el, "AXDescription"),
            placeholder: string(el, "AXPlaceholderValue"),
            identifier: string(el, "AXIdentifier"),
            enabled: boolean(el, "AXEnabled").unwrap_or(true),
            frame: frame(el),
            pid: pid_of(el),
        })
    }

    fn value(&mut self, el: &El) -> Option<String> {
        let v = copy(el, "AXValue")?;
        if let Some(s) = v.downcast_ref::<CFString>() {
            return Some(s.to_string());
        }
        if let Some(b) = v.downcast_ref::<CFBoolean>() {
            return Some(if b.as_bool() { "1" } else { "0" }.into());
        }
        None
    }

    fn children(&mut self, el: &El) -> Vec<El> {
        elements(el, "AXChildren")
    }

    fn perform(&mut self, el: &El, action: &str) -> Result<(), String> {
        // SAFETY: performing a named action on a live element.
        let err = unsafe { el.perform_action(&CFString::from_str(action)) };
        if ok(err) {
            Ok(())
        } else {
            Err(format!("ax: {action} failed ({})", err.0))
        }
    }

    fn set_text(&mut self, el: &El, attribute: &str, text: &str) -> Result<(), String> {
        let value = CFString::from_str(text);
        // SAFETY: setting a string attribute on a live element.
        let err = unsafe { el.set_attribute_value(&CFString::from_str(attribute), &value) };
        if ok(err) {
            Ok(())
        } else {
            Err(format!("ax: setting {attribute} failed ({})", err.0))
        }
    }

    fn set_focused(&mut self, el: &El) -> Result<(), String> {
        // SAFETY: setting AXFocused on a live element.
        let err = unsafe { el.set_attribute_value(&CFString::from_str("AXFocused"), CFBoolean::new(true)) };
        if ok(err) {
            Ok(())
        } else {
            Err(format!("ax: focus failed ({})", err.0))
        }
    }
}

/// Whether this process may use the Accessibility API.
pub fn trusted() -> bool {
    // SAFETY: no arguments.
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}
