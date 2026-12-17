//! Screen capture with ScreenCaptureKit (macOS 14+): one SCScreenshotManager
//! image per frame.
//!
//! Full screen leaves Freefall's own windows out (the filter excludes this
//! process). Private mode builds the filter from the bound app instance
//! only (`includingApplications:` with the target's SCRunningApplication,
//! checked against the bound start time), so the window server renders no
//! other app's pixels; the frame is masked to the target's window rects as
//! well. Any failure means no frame, never a fallback to the full screen.

use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGDataProvider, CGDisplayBounds, CGDisplayMode, CGImage, CGMainDisplayID};
use objc2_core_graphics::{CGDisplayCopyDisplayMode, CGGetActiveDisplayList};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCRunningApplication, SCScreenshotManager, SCShareableContent, SCStreamConfiguration, SCWindow,
};

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;

use super::proc::{self, DarwinProbe};
use crate::pixels;
use crate::target::{Candidate, file_name};
use crate::windows::{self, MacWindow};

const WAIT: Duration = Duration::from_secs(5);
/// kCVPixelFormatType_32BGRA ('BGRA').
const BGRA: u32 = 0x4247_5241;

/// Objective-C objects handed from ScreenCaptureKit's completion queue to
/// the waiting thread, which is the only one that uses them afterwards.
struct Handoff<T>(T);
// SAFETY: the value moves to one waiting thread and is never shared.
unsafe impl<T> Send for Handoff<T> {}

fn error_text(err: *mut NSError, what: &str) -> String {
    // SAFETY: a non-null NSError from the completion handler is valid for the call.
    match unsafe { err.as_ref() } {
        Some(e) => format!("{what}: {}", e.localizedDescription()),
        None => format!("{what} failed"),
    }
}

/// What ScreenCaptureKit can capture now (on-screen windows, no desktop).
pub fn shareable() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        // SAFETY: the content pointer is valid for the call; retain keeps it.
        let r = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(Handoff(c)),
            None => Err(error_text(err, "screen capture (grant Screen Recording)")),
        };
        let _ = tx.send(r);
    });
    // SAFETY: the block lives until ScreenCaptureKit calls it (it copies it).
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &block,
        );
    }
    match rx.recv_timeout(WAIT) {
        Ok(r) => r.map(|h| h.0),
        Err(_) => Err("screen capture: no answer from ScreenCaptureKit".into()),
    }
}

/// The windows in `content`, as the pure rules take them.
pub fn mac_windows(content: &SCShareableContent) -> Vec<MacWindow> {
    // SAFETY: plain getters on objects ScreenCaptureKit returned.
    unsafe {
        content
            .windows()
            .iter()
            .filter_map(|w| {
                let pid = w.owningApplication()?.processID();
                let f = w.frame();
                Some(MacWindow {
                    id: w.windowID(),
                    pid: u32::try_from(pid).ok()?,
                    layer: w.windowLayer() as i64,
                    frame: [f.origin.x, f.origin.y, f.size.width, f.size.height],
                    on_screen: w.isOnScreen(),
                })
            })
            .collect()
    }
}

/// Running apps that ScreenCaptureKit lists, as `--private` candidates.
pub fn candidates(content: &SCShareableContent, probe: &dyn ProcessProbe) -> Vec<Candidate> {
    // SAFETY: plain getters on objects ScreenCaptureKit returned.
    unsafe {
        content
            .applications()
            .iter()
            .filter_map(|app| {
                let pid = u32::try_from(app.processID()).ok()?;
                let start_time = probe.start_time(pid)?;
                let mut names = vec![app.applicationName().to_string(), app.bundleIdentifier().to_string()];
                names.extend(proc::path(pid).as_deref().and_then(file_name));
                names.retain(|n| !n.is_empty());
                Some(Candidate {
                    binding: TargetBinding { pid, start_time },
                    names,
                })
            })
            .collect()
    }
}

/// Active displays, main first: (CGDirectDisplayID, bounds in points, scale).
pub fn displays() -> Vec<(u32, [f64; 4], f64)> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: `ids` holds 16 entries and the call writes at most that many.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err.0 != 0 {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut list: Vec<u32> = ids[..count as usize].to_vec();
    list.sort_by_key(|id| *id != main);
    list.into_iter()
        .map(|id| {
            let b = CGDisplayBounds(id);
            let mode = CGDisplayCopyDisplayMode(id);
            let width = CGDisplayMode::width(mode.as_deref());
            let scale = if width > 0 {
                CGDisplayMode::pixel_width(mode.as_deref()) as f64 / width as f64
            } else {
                1.0
            };
            (id, [b.origin.x, b.origin.y, b.size.width, b.size.height], scale)
        })
        .collect()
}

pub struct SckCapture {
    target: Option<TargetBinding>,
    probe: DarwinProbe,
}

impl SckCapture {
    pub fn new(target: Option<TargetBinding>) -> SckCapture {
        SckCapture {
            target,
            probe: DarwinProbe,
        }
    }

    fn filter(&self, content: &SCShareableContent, display_id: u32) -> Result<Retained<SCContentFilter>, String> {
        // SAFETY: getters and initializers on objects ScreenCaptureKit returned.
        unsafe {
            let display = content
                .displays()
                .iter()
                .find(|d| d.displayID() == display_id)
                .ok_or("screen capture: the display is gone")?;
            let apps = content.applications();
            let none: Retained<NSArray<SCWindow>> = NSArray::new();
            match self.target {
                None => {
                    let own: Vec<Retained<SCRunningApplication>> = apps
                        .iter()
                        .filter(|a| u32::try_from(a.processID()).ok() == Some(proc::own_pid()))
                        .collect();
                    let own = NSArray::from_retained_slice(&own);
                    Ok(SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &own,
                        &none,
                    ))
                }
                Some(t) => {
                    if self.probe.start_time(t.pid) != Some(t.start_time) {
                        return Err("stale_target".into());
                    }
                    let app = apps
                        .iter()
                        .find(|a| u32::try_from(a.processID()).ok() == Some(t.pid))
                        .ok_or("no_target_window")?;
                    let only = NSArray::from_retained_slice(&[app]);
                    Ok(SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &only,
                        &none,
                    ))
                }
            }
        }
    }
}

fn screenshot(filter: &SCContentFilter, config: &SCStreamConfiguration) -> Result<CGImageBox, String> {
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(move |image: *mut CGImage, err: *mut NSError| {
        let r = match std::ptr::NonNull::new(image) {
            // SAFETY: a non-null image is valid for the call; retaining keeps it.
            Some(p) => Ok(Handoff(unsafe { objc2_core_foundation::CFRetained::retain(p) })),
            None => Err(error_text(err, "screen capture")),
        };
        let _ = tx.send(r);
    });
    // SAFETY: the block lives until ScreenCaptureKit calls it (it copies it).
    unsafe {
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(filter, config, Some(&block));
    }
    match rx.recv_timeout(WAIT) {
        Ok(r) => r.map(|h| h.0),
        Err(_) => Err("screen capture: no image from ScreenCaptureKit".into()),
    }
}

/// A captured image, kept only until its pixels are copied out.
type CGImageBox = objc2_core_foundation::CFRetained<CGImage>;

/// BGRA pixels of a CGImage: (bytes, width, height, stride).
fn image_pixels(image: &CGImage) -> Result<(Vec<u8>, u32, u32, usize), String> {
    let img = Some(image);
    if CGImage::bits_per_pixel(img) != 32 {
        return Err("screen capture: unexpected pixel format".into());
    }
    let data = CGDataProvider::data(CGImage::data_provider(img).as_deref()).ok_or("screen capture: no pixel data")?;
    Ok((
        data.to_vec(),
        CGImage::width(img) as u32,
        CGImage::height(img) as u32,
        CGImage::bytes_per_row(img),
    ))
}

impl Capture for SckCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        displays()
            .into_iter()
            .enumerate()
            .map(|(i, (_, b, scale))| DisplayInfo {
                id: i as u32 + 1,
                width_pt: b[2],
                height_pt: b[3],
                scale,
                origin: [b[0], b[1]],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        displays().get(display.checked_sub(1)? as usize).map(|d| d.1)
    }

    fn windows(&self) -> Vec<WindowInfo> {
        match shareable() {
            Ok(content) => windows::infos(&mac_windows(&content), &self.probe, proc::own_pid()),
            Err(_) => Vec::new(),
        }
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let all = displays();
        let (id, bounds, scale) = *all
            .get(display.checked_sub(1).ok_or("unknown display")? as usize)
            .ok_or("unknown display")?;
        if plan.keep.is_some() != self.target.is_some() {
            return Err("Private mode without a bound target".into());
        }
        let content = shareable()?;
        let filter = self.filter(&content, id)?;
        let region = plan.region;
        let [w, h] = pixels::frame_size(region[2], region[3], scale, pixels::MAX_EDGE);
        // SAFETY: setters on a configuration this thread owns.
        let config = unsafe {
            let c = SCStreamConfiguration::new();
            c.setWidth(w as usize);
            c.setHeight(h as usize);
            c.setSourceRect(CGRect {
                origin: CGPoint {
                    x: region[0] - bounds[0],
                    y: region[1] - bounds[1],
                },
                size: CGSize {
                    width: region[2],
                    height: region[3],
                },
            });
            c.setPixelFormat(BGRA);
            c.setShowsCursor(true);
            c
        };
        let image = screenshot(&filter, &config)?;
        let (data, iw, ih, stride) = image_pixels(&image)?;
        let keep: Option<Vec<[i64; 4]>> = plan
            .keep
            .as_ref()
            .map(|rects| rects.iter().map(|r| pixels::to_frame(*r, region, [iw, ih])).collect());
        let rgb = pixels::bgra_to_rgb(&data, iw, ih, stride, keep.as_deref())?;
        Ok(Frame {
            jpeg: pixels::jpeg(&rgb, iw, ih, pixels::JPEG_QUALITY)?,
            width: iw,
            height: ih,
            owner: self.target,
        })
    }
}
