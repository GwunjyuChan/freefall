//! The AppKit shell: a menu-bar item whose menu is [`app::menu`], text
//! fields in alerts for what [`App::act`] asks, and a timer that takes in
//! session events. Everything runs on the main thread; the session runs on
//! its own (see `worker`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff,
    NSControlStateValueOn, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSTextField, NSVariableStatusItemLength,
};
use objc2_foundation::{NSLocale, NSPoint, NSRect, NSSize, NSString, NSTimer};

use crate::app::{self, Action, App, Ask, BackendsFactory, Item, Platform};
use crate::brain;
use crate::i18n::{Lang, Text, t};
use crate::settings::{self, Settings};

struct Shell {
    app: App,
    status: Retained<NSStatusItem>,
    target: Retained<MenuTarget>,
    /// The action behind each menu item's tag.
    actions: Vec<Action>,
}

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the class has no ivars.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FreefallRustMenuTarget"]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, item: &NSMenuItem) {
            let tag = item.tag();
            let action = SHELL.with(|s| {
                s.borrow()
                    .as_ref()
                    .and_then(|sh| usize::try_from(tag).ok().and_then(|i| sh.actions.get(i).cloned()))
            });
            if let Some(a) = action {
                perform(a);
            }
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: plain init of an NSObject subclass without ivars.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("the shell runs on the main thread")
}

fn build_items(items: &[Item], menu: &NSMenu, target: &MenuTarget, actions: &mut Vec<Action>) {
    let mtm = mtm();
    for it in items {
        if it.separator {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        }
        let title = NSString::from_str(&it.title);
        let action = it.action.as_ref().map(|_| sel!(menuAction:));
        // SAFETY: the selector is implemented by MenuTarget, the item's target.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &title, action, &NSString::new())
        };
        if let Some(a) = &it.action {
            item.setTag(actions.len() as isize);
            actions.push(a.clone());
            // SAFETY: the target lives as long as the shell.
            unsafe { item.setTarget(Some(target)) };
        }
        item.setEnabled(it.enabled);
        item.setState(if it.checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        if !it.children.is_empty() {
            let sub = NSMenu::new(mtm);
            sub.setAutoenablesItems(false);
            build_items(&it.children, &sub, target, actions);
            item.setSubmenu(Some(&sub));
        }
        menu.addItem(&item);
    }
}

/// Redraw the menu and the menu-bar title from the app state.
fn redraw(sh: &mut Shell) {
    let mtm = mtm();
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let mut actions = Vec::new();
    build_items(&app::menu(&sh.app), &menu, &sh.target, &mut actions);
    sh.actions = actions;
    sh.status.setMenu(Some(&menu));
    if let Some(button) = sh.status.button(mtm) {
        let mark = match sh.app.phase {
            app::Phase::Working => "Freefall ●",
            app::Phase::Failed(_) => "Freefall !",
            _ => "Freefall",
        };
        button.setTitle(&NSString::from_str(mark));
    }
}

/// Ask for one line of text. None when cancelled.
fn ask_text(lang: Lang, title: Text, hint: &str, current: &str) -> Option<String> {
    let mtm = mtm();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(t(title, lang)));
    alert.setInformativeText(&NSString::from_str(hint));
    alert.addButtonWithTitle(&NSString::from_str(t(Text::Send, lang)));
    alert.addButtonWithTitle(&NSString::from_str(t(Text::Cancel, lang)));
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(360.0, 24.0));
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame);
    field.setStringValue(&NSString::from_str(current));
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));
    NSApplication::sharedApplication(mtm).activate();
    (alert.runModal() == NSAlertFirstButtonReturn).then(|| field.stringValue().to_string())
}

fn show_error(lang: Lang, text: &str) {
    let alert = NSAlert::new(mtm());
    alert.setMessageText(&NSString::from_str(t(Text::AppName, lang)));
    alert.setInformativeText(&NSString::from_str(text));
    alert.runModal();
}

/// Run a menu action, asking the user for text where it needs some.
fn perform(action: Action) {
    let ask = SHELL.with(|s| s.borrow_mut().as_mut().and_then(|sh| sh.app.act(action)));
    if let Some(ask) = ask {
        let lang = SHELL
            .with(|s| s.borrow().as_ref().map(|sh| sh.app.lang()))
            .unwrap_or(Lang::En);
        let (title, hint, current) = match &ask {
            Ask::Task => (
                Text::NewTaskTitle,
                t(Text::NewTaskHint, lang).to_string(),
                String::new(),
            ),
            Ask::App { current } => (
                Text::ShareAppTitle,
                t(Text::ShareAppHint, lang).to_string(),
                current.clone(),
            ),
            Ask::Model { current } => (Text::ModelTitle, t(Text::ModelHint, lang).to_string(), current.clone()),
            Ask::BaseUrl { current } => (
                Text::BaseUrlTitle,
                t(Text::BaseUrlHint, lang).to_string(),
                current.clone(),
            ),
        };
        // The modal runs outside the borrow: the timer may fire meanwhile.
        if let Some(value) = ask_text(lang, title, &hint, &current) {
            let result = SHELL.with(|s| s.borrow_mut().as_mut().map(|sh| sh.app.answer(&ask, &value)));
            if let Some(Err(why)) = result {
                show_error(lang, why);
            }
        }
    }
    let quit = SHELL.with(|s| {
        let mut b = s.borrow_mut();
        let sh = b.as_mut()?;
        redraw(sh);
        Some(sh.app.quit)
    });
    if quit == Some(true) {
        NSApplication::sharedApplication(mtm()).terminate(None::<&AnyObject>);
    }
}

fn system_lang() -> Lang {
    let first = NSLocale::preferredLanguages().firstObject().map(|s| s.to_string());
    Lang::from_locale(&first.unwrap_or_default())
}

/// Backends for each session: the keyboard layout is read here, on the main
/// thread (Text Input Sources require it); the rest on the session's thread.
fn platform() -> Platform {
    Box::new(|| {
        let layout = Some(freefall_macos::mac::layout::current());
        let factory: BackendsFactory = Box::new(move |mode, private| {
            let real = freefall_macos::mac::build_with_layout(mode, private, layout)?;
            let monitor = freefall_macos::require_monitor(mode, real.monitor)?;
            Ok((real.backends, real.target, freefall_macos::user_monitor(monitor)))
        });
        factory
    })
}

pub fn run() {
    let mtm = mtm();
    let ns_app = NSApplication::sharedApplication(mtm);
    ns_app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = home.as_deref().map(settings::default_path);
    let settings = path.as_deref().map(Settings::load).unwrap_or_default();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from));
    let path_env = std::env::var("PATH").ok();
    let brain_exe = brain::find(exe_dir.as_deref(), home.as_deref(), path_env.as_deref(), &|p| {
        p.is_file()
    });
    let env: Vec<(String, String)> = std::env::vars().collect();
    let app = App::new(settings, path, system_lang(), platform(), brain_exe, env);
    let status = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let mut shell = Shell {
        app,
        status,
        target: MenuTarget::new(mtm),
        actions: Vec::new(),
    };
    redraw(&mut shell);
    SHELL.with(|s| *s.borrow_mut() = Some(shell));
    let tick = RcBlock::new(|_timer: NonNull<NSTimer>| {
        SHELL.with(|s| {
            if let Ok(mut b) = s.try_borrow_mut()
                && let Some(sh) = b.as_mut()
                && sh.app.tick()
            {
                redraw(sh);
            }
        });
    });
    // SAFETY: the block lives for the process (the timer repeats until exit).
    let _timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.25, true, &tick) };
    // Open a session at start, so the first task does not wait for the brain.
    SHELL.with(|s| {
        if let Some(sh) = s.borrow_mut().as_mut() {
            sh.app.connect();
            redraw(sh);
        }
    });
    ns_app.run();
}
