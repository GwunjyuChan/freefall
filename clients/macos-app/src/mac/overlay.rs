//! The overlay: a small dark pill near the bottom of the main screen that
//! shows what Freefall hears and does. It never takes a click or the focus,
//! shows on every Space, and is left out of the frames sent to the brain
//! (full-screen capture excludes the app's own windows).

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSScreen, NSStatusWindowLevel, NSTextAlignment, NSTextField, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

const HEIGHT: f64 = 40.0;
const PAD: f64 = 18.0;

pub struct Overlay {
    window: Retained<NSWindow>,
    label: Retained<NSTextField>,
    shown: Option<String>,
}

impl Overlay {
    pub fn new(mtm: MainThreadMarker) -> Overlay {
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(240.0, HEIGHT));
        // SAFETY: a plain borderless window, kept alive by `Overlay`.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the window is owned here, not released on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::colorWithCalibratedWhite_alpha(0.08, 0.86)));
        window.setIgnoresMouseEvents(true);
        window.setHasShadow(true);
        window.setLevel(NSStatusWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let label = NSTextField::labelWithString(&NSString::new(), mtm);
        label.setTextColor(Some(&NSColor::whiteColor()));
        label.setFont(Some(&NSFont::systemFontOfSize(15.0)));
        label.setAlignment(NSTextAlignment::Center);
        if let Some(view) = window.contentView() {
            view.addSubview(&label);
        }
        Overlay {
            window,
            label,
            shown: None,
        }
    }

    /// Show `text`, or hide on None. Cheap when nothing changed.
    pub fn set(&mut self, text: Option<String>, mtm: MainThreadMarker) {
        if text == self.shown {
            return;
        }
        match &text {
            None => self.window.orderOut(None::<&AnyObject>),
            Some(t) => {
                self.label.setStringValue(&NSString::from_str(t));
                self.label.sizeToFit();
                let size = self.label.frame().size;
                let width = (size.width + 2.0 * PAD).clamp(160.0, 720.0);
                self.label.setFrame(NSRect::new(
                    NSPoint::new(PAD, (HEIGHT - size.height) / 2.0),
                    NSSize::new(width - 2.0 * PAD, size.height),
                ));
                let screen = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame());
                let origin = screen.map_or(NSPoint::new(100.0, 100.0), |f| {
                    NSPoint::new(f.origin.x + (f.size.width - width) / 2.0, f.origin.y + 72.0)
                });
                self.window
                    .setFrame_display(NSRect::new(origin, NSSize::new(width, HEIGHT)), true);
                self.window.orderFrontRegardless();
            }
        }
        self.shown = text;
    }
}
