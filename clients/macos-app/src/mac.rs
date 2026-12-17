//! The AppKit shell: a menu-bar item whose menu is [`app::menu`], text
//! fields in alerts for what [`App::act`] asks, global hot keys (hold to
//! talk, press to type a task), the microphone, the overlay, the permission
//! guide, and a timer that takes in session events. Everything runs on the
//! main thread; the session runs on its own (see `worker`), the microphone
//! tap on AVFoundation's audio thread.

mod hotkey;
mod keychain;
mod mic;
mod overlay;
mod perms;
mod settings_window;

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::ptr::NonNull;
use std::time::Instant;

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
use crate::permissions::Permission;
use crate::settings::{self, Settings};
use crate::shortcut::{self, Shortcut};

struct Shell {
    app: App,
    status: Retained<NSStatusItem>,
    target: Retained<MenuTarget>,
    /// The action behind each menu item's tag.
    actions: Vec<Action>,
    overlay: overlay::Overlay,
    mic: Option<mic::Mic>,
    level: mic::Level,
    talk_key: Option<hotkey::HotKey>,
    open_key: Option<hotkey::HotKey>,
    ticks: u32,
}

const TALK_ID: u32 = 1;
const OPEN_ID: u32 = 2;

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
    /// An alert is open: the type-a-task hot key does not open a second one.
    static MODAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn run_modal(alert: &NSAlert) -> objc2_app_kit::NSModalResponse {
    MODAL.set(true);
    let r = alert.runModal();
    MODAL.set(false);
    r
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

/// Ask for one line of text (hidden as typed when `secret`). None when cancelled.
fn ask_text(lang: Lang, title: Text, hint: &str, current: &str, secret: bool) -> Option<String> {
    let mtm = mtm();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(t(title, lang)));
    alert.setInformativeText(&NSString::from_str(hint));
    alert.addButtonWithTitle(&NSString::from_str(t(Text::Send, lang)));
    alert.addButtonWithTitle(&NSString::from_str(t(Text::Cancel, lang)));
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(360.0, 24.0));
    let field: Retained<NSTextField> = if secret {
        // SAFETY: NSSecureTextField's designated initializer; it is an NSTextField.
        let f: Retained<objc2_app_kit::NSSecureTextField> =
            unsafe { msg_send![objc2_app_kit::NSSecureTextField::alloc(mtm), initWithFrame: frame] };
        Retained::into_super(f)
    } else {
        NSTextField::initWithFrame(NSTextField::alloc(mtm), frame)
    };
    field.setStringValue(&NSString::from_str(current));
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));
    NSApplication::sharedApplication(mtm).activate();
    (run_modal(&alert) == NSAlertFirstButtonReturn).then(|| field.stringValue().to_string())
}

fn show_error(lang: Lang, text: &str) {
    let alert = NSAlert::new(mtm());
    alert.setMessageText(&NSString::from_str(t(Text::AppName, lang)));
    alert.setInformativeText(&NSString::from_str(text));
    run_modal(&alert);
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
            Ask::Speech { current } => (
                Text::SpeechTitle,
                t(Text::SpeechHint, lang).to_string(),
                current.clone(),
            ),
            Ask::Key { .. } => (Text::KeyTitle, t(Text::KeyHint, lang).to_string(), String::new()),
            Ask::Settings(form) => {
                open_settings(lang, (**form).clone());
                return after_action();
            }
            Ask::Permission(p) => {
                perms::request(*p);
                return after_action();
            }
            Ask::Setup(missing) => {
                show_setup(lang, missing);
                return after_action();
            }
        };
        // The modal runs outside the borrow: the timer may fire meanwhile.
        let secret = matches!(ask, Ask::Key { .. });
        if let Some(value) = ask_text(lang, title, &hint, &current, secret) {
            let result = SHELL.with(|s| s.borrow_mut().as_mut().map(|sh| sh.app.answer(&ask, &value)));
            if let Some(Err(why)) = result {
                show_error(lang, why);
            }
        }
    }
    after_action();
}

/// Redraw, follow a changed talk shortcut, and quit when asked.
fn after_action() {
    let quit = SHELL.with(|s| {
        let mut b = s.borrow_mut();
        let sh = b.as_mut()?;
        sync_hot_keys(sh);
        redraw(sh);
        Some(sh.app.quit)
    });
    if quit == Some(true) {
        NSApplication::sharedApplication(mtm()).terminate(None::<&AnyObject>);
    }
}

fn open_settings(lang: Lang, form: crate::form::Form) {
    let talk_auto = SHELL
        .with(|s| s.borrow().as_ref().map(|sh| sh.app.talk_auto))
        .unwrap_or(shortcut::TALK);
    let hooks = settings_window::Hooks {
        switch_vendor: Box::new(|f, vendor| {
            SHELL.with(|s| {
                if let Some(sh) = s.borrow().as_ref() {
                    f.switch_vendor(&sh.app.settings, vendor);
                }
            });
        }),
        save: Box::new(|f| {
            let r = SHELL
                .with(|s| {
                    s.borrow_mut()
                        .as_mut()
                        .map(|sh| sh.app.apply_form(f).map_err(str::to_string))
                })
                .unwrap_or(Ok(()));
            after_action();
            r
        }),
        key_state: Box::new(move |vendor| {
            let saved = SHELL.with(|s| s.borrow().as_ref().is_some_and(|sh| sh.app.key_saved_for(vendor)));
            t(if saved { Text::KeySaved } else { Text::KeyNone }, lang).to_string()
        }),
    };
    settings_window::open(lang, form, talk_auto, hooks);
}

/// The permission guide: what is missing and why, with a button to the
/// first one's System Settings pane.
fn show_setup(lang: Lang, missing: &[Permission]) {
    let alert = NSAlert::new(mtm());
    alert.setMessageText(&NSString::from_str(t(Text::SetupTitle, lang)));
    let body = if missing.is_empty() {
        t(Text::SetupDone, lang).to_string()
    } else {
        let lines: Vec<String> = missing
            .iter()
            .map(|p| format!("• {}: {}", t(p.name(), lang), t(p.why(), lang)))
            .collect();
        format!("{}\n\n{}", t(Text::SetupBody, lang), lines.join("\n"))
    };
    alert.setInformativeText(&NSString::from_str(&body));
    if let Some(first) = missing.first() {
        alert.addButtonWithTitle(&NSString::from_str(t(Text::OpenSettings, lang)));
        alert.addButtonWithTitle(&NSString::from_str(t(Text::Later, lang)));
        NSApplication::sharedApplication(mtm()).activate();
        if run_modal(&alert) == NSAlertFirstButtonReturn {
            perms::request(*first);
        }
    } else {
        NSApplication::sharedApplication(mtm()).activate();
        run_modal(&alert);
    }
}

/// Register the hot keys the settings ask for (again when they changed).
fn sync_hot_keys(sh: &mut Shell) {
    let want = sh.app.talk_shortcut();
    if sh.talk_key.as_ref().map(|k| k.shortcut) != Some(want) {
        sh.talk_key = None; // unregister the old one first
        sh.talk_key = register(&mut sh.app, TALK_ID, want);
    }
    if sh.open_key.is_none() {
        sh.open_key = register(&mut sh.app, OPEN_ID, shortcut::OPEN_BOX);
    }
}

fn register(app: &mut App, id: u32, s: Shortcut) -> Option<hotkey::HotKey> {
    match hotkey::register(id, s) {
        Ok(k) => Some(k),
        Err(taken) => {
            let why = if taken {
                s.display()
            } else {
                format!("{} (?)", s.display())
            };
            app.note = Some(format!("{}{why}", app.text(Text::HotkeyTaken)));
            None
        }
    }
}

/// A hot key went down or up.
fn on_hot_key(id: u32, down: bool) {
    if id == OPEN_ID {
        if down && !MODAL.get() {
            perform(Action::NewTask);
        }
        return;
    }
    SHELL.with(|s| {
        let Ok(mut b) = s.try_borrow_mut() else { return };
        let Some(sh) = b.as_mut() else { return };
        if down {
            if sh.app.listening || sh.mic.is_some() {
                return; // key repeat
            }
            if sh.app.talk_start() {
                match mic::start(sh.app.audio_sink(), sh.level.clone()) {
                    Ok(m) => sh.mic = Some(m),
                    Err(e) => sh.app.talk_failed(&e),
                }
            }
        } else {
            if let Some(m) = sh.mic.take() {
                m.stop();
            }
            sh.app.talk_end();
        }
        let text = sh.app.overlay(Instant::now());
        sh.overlay.set(text, mtm());
        redraw(sh);
    });
}

/// One value from the user's preferences, as `plutil -extract KEY raw`
/// prints it (see [`shortcut::system_holds`]).
fn read_pref(key: &str) -> Option<String> {
    let (domain, path) = key.split_once(':')?;
    let file = match domain {
        "symbolichotkeys" => "com.apple.symbolichotkeys.plist",
        "hitoolbox" => "com.apple.HIToolbox.plist",
        _ => return None,
    };
    let plist = PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/Preferences")
        .join(file);
    let out = Command::new("/usr/bin/plutil")
        .args(["-extract", path, "raw", "-o", "-"])
        .arg(plist)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn system_lang_of_shell() -> Lang {
    SHELL
        .with(|s| s.borrow().as_ref().map(|sh| sh.app.lang()))
        .unwrap_or(Lang::En)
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
    let mut app = App::new(settings, path, system_lang(), platform(), brain_exe, env)
        .with_keys(Box::new(keychain::Keychain::new()));
    app.talk_auto = shortcut::default_talk(&read_pref);
    app.granted = perms::read();
    let status = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let mut shell = Shell {
        app,
        status,
        target: MenuTarget::new(mtm),
        actions: Vec::new(),
        overlay: overlay::Overlay::new(mtm),
        mic: None,
        level: Default::default(),
        talk_key: None,
        open_key: None,
        ticks: 0,
    };
    if let Err(e) = hotkey::install(Box::new(on_hot_key)) {
        shell.app.note = Some(e);
    } else {
        sync_hot_keys(&mut shell);
    }
    redraw(&mut shell);
    SHELL.with(|s| *s.borrow_mut() = Some(shell));
    let tick = RcBlock::new(|_timer: NonNull<NSTimer>| {
        SHELL.with(|s| {
            let Ok(mut b) = s.try_borrow_mut() else { return };
            let Some(sh) = b.as_mut() else { return };
            sh.app.level = mic::level_of(&sh.level);
            let mut changed = sh.app.tick();
            // Permissions change in System Settings: read them every 2 s.
            sh.ticks = sh.ticks.wrapping_add(1);
            if sh.ticks % 20 == 0 {
                let now = perms::read();
                changed |= now != sh.app.granted;
                sh.app.granted = now;
            }
            let text = sh.app.overlay(Instant::now());
            sh.overlay.set(text, self::mtm());
            if changed {
                redraw(sh);
            }
        });
    });
    // SAFETY: the block lives for the process (the timer repeats until exit).
    let _timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.1, true, &tick) };
    // Open a session at start, so the first task does not wait for the brain.
    let setup = SHELL.with(|s| {
        let mut b = s.borrow_mut();
        let sh = b.as_mut()?;
        sh.app.connect();
        redraw(sh);
        sh.app.onboarding()
    });
    // First launch: the permission guide, if anything is missing.
    if let Some(Ask::Setup(missing)) = setup {
        show_setup(system_lang_of_shell(), &missing);
    }
    ns_app.run();
}
