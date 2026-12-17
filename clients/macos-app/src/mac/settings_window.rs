//! The settings window: one form for the model (provider, name, address,
//! API key), voice (speech to text, talk key), language, mode and sharing.
//! It shows a [`Form`]; Save hands the edited form to the app, which checks
//! every field and applies all or none ([`crate::app::App::apply_form`]).

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSControlStateValueOff, NSControlStateValueOn, NSPopUpButton,
    NSSecureTextField, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::form::{self, Form, LANGUAGES, MODES, TALK_CHOICES};
use crate::i18n::{Lang, Text, t};
use crate::settings::PROVIDERS;
use crate::shortcut::Shortcut;

const W: f64 = 560.0;
const LABEL_W: f64 = 150.0;
const ROW: f64 = 34.0;

pub type SwitchVendor = Box<dyn Fn(&mut Form, &'static str)>;
pub type SaveForm = Box<dyn Fn(&Form) -> Result<(), String>>;

/// What the window needs from the app.
pub struct Hooks {
    /// The provider changed: refill the form for it.
    pub switch_vendor: SwitchVendor,
    /// Save: Err is the text to show; Ok closes the window.
    pub save: SaveForm,
    /// The key field's placeholder for a provider (saved / not set / not needed).
    pub key_state: Box<dyn Fn(&'static str) -> String>,
}

struct Win {
    window: Retained<NSWindow>,
    _target: Retained<Target>,
    form: Form,
    hooks: Hooks,
    provider: Retained<NSPopUpButton>,
    model: Retained<NSTextField>,
    base_url: Retained<NSTextField>,
    key: Retained<NSSecureTextField>,
    remove_key: Retained<NSButton>,
    stt: Retained<NSTextField>,
    talk: Retained<NSPopUpButton>,
    language: Retained<NSPopUpButton>,
    mode: Retained<NSPopUpButton>,
    share: Retained<NSTextField>,
    lang: Lang,
}

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the class has no ivars.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FreefallRustSettingsTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(providerChanged:))]
        fn provider_changed(&self, _sender: &AnyObject) {
            WIN.with(|w| {
                if let Some(win) = w.borrow_mut().as_mut() {
                    read_fields(win);
                    let i = usize::try_from(win.provider.indexOfSelectedItem()).unwrap_or(0);
                    let vendor = PROVIDERS.get(i).map_or(PROVIDERS[0].vendor, |p| p.vendor);
                    let mut f = win.form.clone();
                    (win.hooks.switch_vendor)(&mut f, vendor);
                    win.form = f;
                    show_fields(win);
                }
            });
        }

        #[unsafe(method(save:))]
        fn save(&self, _sender: &AnyObject) {
            let result = WIN.with(|w| {
                let mut b = w.borrow_mut();
                let win = b.as_mut()?;
                read_fields(win);
                Some(((win.hooks.save)(&win.form), win.lang))
            });
            match result {
                Some((Ok(()), _)) => close(),
                Some((Err(why), lang)) => super::show_error(lang, &why),
                None => {}
            }
        }

        #[unsafe(method(cancel:))]
        fn cancel(&self, _sender: &AnyObject) {
            close();
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: plain init of an NSObject subclass without ivars.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn close() {
    let win = WIN.with(|w| w.borrow_mut().take());
    if let Some(win) = win {
        win.window.close();
    }
}

fn popup(mtm: MainThreadMarker, items: &[String], target: Option<(&Target, Sel)>) -> Retained<NSPopUpButton> {
    let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
    for it in items {
        p.addItemWithTitle(&ns(it));
    }
    if let Some((target, action)) = target {
        // SAFETY: the target outlives the window (kept in `Win`); the selector exists.
        unsafe {
            p.setTarget(Some(target));
            p.setAction(Some(action));
        }
    }
    p
}

fn field(mtm: MainThreadMarker) -> Retained<NSTextField> {
    NSTextField::textFieldWithString(&NSString::new(), mtm)
}

fn index_of<T: PartialEq>(list: &[T], v: &T) -> isize {
    list.iter().position(|x| x == v).unwrap_or(0) as isize
}

/// Put the form into the controls.
fn show_fields(win: &Win) {
    let f = &win.form;
    win.provider.selectItemAtIndex(f.provider_index() as isize);
    win.model.setStringValue(&ns(&f.model));
    win.base_url.setStringValue(&ns(&f.base_url));
    win.base_url.setEnabled(f.has_base_url());
    win.key.setStringValue(&NSString::new());
    win.key.setEnabled(f.key_env().is_some());
    let placeholder = match f.key_env() {
        Some(_) => (win.hooks.key_state)(f.vendor),
        None => t(Text::KeyNotNeeded, win.lang).to_string(),
    };
    win.key.setPlaceholderString(Some(&ns(&placeholder)));
    win.remove_key.setState(NSControlStateValueOff);
    win.remove_key.setEnabled(f.key_env().is_some());
    win.stt.setStringValue(&ns(&f.stt));
    win.talk.selectItemAtIndex(index_of(&TALK_CHOICES, &f.talk));
    win.language.selectItemAtIndex(index_of(&LANGUAGES, &f.language));
    win.mode.selectItemAtIndex(index_of(&MODES, &f.mode));
    win.share.setStringValue(&ns(&f.share_app));
}

/// Read the controls back into the form.
fn read_fields(win: &mut Win) {
    let pick = |p: &NSPopUpButton| usize::try_from(p.indexOfSelectedItem()).unwrap_or(0);
    let f = &mut win.form;
    f.model = win.model.stringValue().to_string();
    f.base_url = win.base_url.stringValue().to_string();
    f.key = win.key.stringValue().to_string();
    f.remove_key = win.remove_key.state() == NSControlStateValueOn;
    f.stt = win.stt.stringValue().to_string();
    f.talk = TALK_CHOICES.get(pick(&win.talk)).copied().flatten();
    f.language = LANGUAGES.get(pick(&win.language)).copied().unwrap_or_default();
    f.mode = MODES.get(pick(&win.mode)).copied().unwrap_or_default();
    f.share_app = win.share.stringValue().to_string();
}

/// Open the window (or bring the open one to the front).
pub fn open(lang: Lang, form: Form, talk_auto: Shortcut, hooks: Hooks) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let open_already = WIN.with(|w| w.borrow().as_ref().map(|win| win.window.clone()));
    if let Some(window) = open_already {
        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(mtm).activate();
        return;
    }
    let rows: [(Text, &str); 9] = [
        (Text::FieldProvider, ""),
        (Text::ModelTitle, ""),
        (Text::BaseUrlTitle, ""),
        (Text::KeyTitle, ""),
        (Text::SpeechTitle, ""),
        (Text::TalkKey, ""),
        (Text::LanguageMenu, ""),
        (Text::ModeMenu, ""),
        (Text::FieldShare, ""),
    ];
    let height = ROW * (rows.len() as f64 + 1.0) + 70.0;
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, height));
    // SAFETY: a plain titled window, owned by `Win`.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: owned here; not released on close.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&ns(t(Text::SettingsTitle, lang)));
    let target = Target::new(mtm);
    let provider = popup(mtm, &form::provider_labels(), Some((&target, sel!(providerChanged:))));
    let model = field(mtm);
    let base_url = field(mtm);
    base_url.setPlaceholderString(Some(&ns(t(Text::BaseUrlHint, lang))));
    // SAFETY: NSSecureTextField's designated initializer.
    let key: Retained<NSSecureTextField> =
        unsafe { msg_send![NSSecureTextField::alloc(mtm), initWithFrame: NSRect::ZERO] };
    // SAFETY: no target or action.
    let remove_key =
        unsafe { NSButton::checkboxWithTitle_target_action(&ns(t(Text::ClearKey, lang)), None, None, mtm) };
    let stt = field(mtm);
    stt.setPlaceholderString(Some(&ns(t(Text::SpeechDefault, lang))));
    let talk = popup(mtm, &form::talk_labels(lang, talk_auto), None);
    let language = popup(mtm, &form::language_labels(lang), None);
    let mode = popup(mtm, &form::mode_labels(lang), None);
    let share = field(mtm);
    share.setPlaceholderString(Some(&ns(t(Text::FieldShareHint, lang))));
    let Some(view) = window.contentView() else { return };
    let controls: [&NSView; 9] = [
        &provider, &model, &base_url, &key, &stt, &talk, &language, &mode, &share,
    ];
    for (i, ((label, _), control)) in rows.iter().zip(controls).enumerate() {
        let y = height - 30.0 - ROW * (i as f64 + 1.0);
        let l = NSTextField::labelWithString(&ns(t(*label, lang)), mtm);
        l.setFrame(NSRect::new(NSPoint::new(20.0, y + 4.0), NSSize::new(LABEL_W, 20.0)));
        view.addSubview(&l);
        let width = if i == 3 { 200.0 } else { W - LABEL_W - 50.0 };
        control.setFrame(NSRect::new(NSPoint::new(LABEL_W + 30.0, y), NSSize::new(width, 26.0)));
        view.addSubview(control);
        if i == 3 {
            remove_key.setFrame(NSRect::new(
                NSPoint::new(LABEL_W + 240.0, y),
                NSSize::new(W - LABEL_W - 260.0, 26.0),
            ));
            view.addSubview(&remove_key);
        }
    }
    // SAFETY: the target outlives the window (kept in `Win`); the selectors exist.
    let (save, cancel) = unsafe {
        (
            NSButton::buttonWithTitle_target_action(&ns(t(Text::Save, lang)), Some(&target), Some(sel!(save:)), mtm),
            NSButton::buttonWithTitle_target_action(
                &ns(t(Text::Cancel, lang)),
                Some(&target),
                Some(sel!(cancel:)),
                mtm,
            ),
        )
    };
    save.setKeyEquivalent(&ns("\r"));
    save.setFrame(NSRect::new(NSPoint::new(W - 120.0, 20.0), NSSize::new(100.0, 30.0)));
    cancel.setFrame(NSRect::new(NSPoint::new(W - 230.0, 20.0), NSSize::new(100.0, 30.0)));
    view.addSubview(&save);
    view.addSubview(&cancel);
    let win = Win {
        window: window.clone(),
        _target: target,
        form,
        hooks,
        provider,
        model,
        base_url,
        key,
        remove_key,
        stt,
        talk,
        language,
        mode,
        share,
        lang,
    };
    show_fields(&win);
    WIN.with(|w| *w.borrow_mut() = Some(win));
    window.center();
    window.makeKeyAndOrderFront(None);
    NSApplication::sharedApplication(mtm).activate();
}
