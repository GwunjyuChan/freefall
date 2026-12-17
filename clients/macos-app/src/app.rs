//! The app's state and the menu built from it. Pure apart from the threads
//! it starts, so the whole flow (settings, language switch, brain start,
//! session events) is tested on any OS with fake backends and a fake brain.
//!
//! The menu-bar shell (`mac`) only draws [`menu`] and calls [`App::act`] /
//! [`App::submit`]; a timer calls [`App::tick`] to take in session events.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_client_core::session::UserMonitor;

use crate::brain::{self, Brain};
use crate::form::Form;
use crate::i18n::{Lang, LangChoice, Text, t};
use crate::keystore::{self, KeyStore, MemStore};
use crate::permissions::{Granted, Permission};
use crate::settings::{AppMode, PROVIDERS, Settings};
use crate::shortcut::{self, Shortcut};
use crate::voice;
use crate::worker::{self, Cmd, Event, Spec};

/// What a session runs on: built on the session's thread (backends are not
/// `Send`). Returns the backends, the app instance Private mode bound to,
/// and the user-input monitor.
pub type BackendsFactory =
    Box<dyn FnOnce(Mode, Option<&str>) -> Result<(Backends, Option<TargetBinding>, UserMonitor), String> + Send>;

/// Makes a factory for each new session.
pub type Platform = Box<dyn Fn() -> BackendsFactory>;

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Off,
    Starting,
    Ready,
    Working,
    Stopped,
    Failed(String),
}

/// A menu command.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    NewTask,
    Stop,
    Reconnect,
    SetMode(AppMode),
    ShareScreen,
    ShareApp,
    SetVendor(&'static str),
    ChooseModel,
    ChooseBaseUrl,
    ChooseKey,
    OpenSettings,
    SetLanguage(LangChoice),
    /// The hold-to-talk shortcut; None picks one for this Mac.
    SetTalk(Option<Shortcut>),
    ChooseSpeech,
    OpenPermission(Permission),
    Setup,
    Quit,
}

/// What the shell must ask the user for after an action: a text field, or
/// a permission to request (or open in System Settings), or the guide.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    Task,
    App {
        current: String,
    },
    Model {
        current: String,
    },
    BaseUrl {
        current: String,
    },
    Speech {
        current: String,
    },
    Permission(Permission),
    /// The permission guide, with what is missing (empty: all set).
    Setup(Vec<Permission>),
    /// The API key of the chosen provider (env var name).
    Key {
        account: &'static str,
    },
    /// The settings window, filled in.
    Settings(Box<Form>),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub title: String,
    pub action: Option<Action>,
    pub checked: bool,
    pub enabled: bool,
    pub children: Vec<Item>,
    pub separator: bool,
}

impl Item {
    fn action(title: impl Into<String>, action: Action) -> Item {
        Item {
            title: title.into(),
            action: Some(action),
            enabled: true,
            ..Default::default()
        }
    }
    fn check(title: impl Into<String>, action: Action, checked: bool) -> Item {
        Item {
            checked,
            ..Item::action(title, action)
        }
    }
    fn label(title: impl Into<String>) -> Item {
        Item {
            title: title.into(),
            ..Default::default()
        }
    }
    fn separator() -> Item {
        Item {
            separator: true,
            ..Default::default()
        }
    }
    fn submenu(title: impl Into<String>, children: Vec<Item>) -> Item {
        Item {
            title: title.into(),
            enabled: true,
            children,
            ..Default::default()
        }
    }
}

struct Running {
    cmds: Sender<Cmd>,
    events: Receiver<Event>,
}

pub struct App {
    pub settings: Settings,
    settings_path: Option<PathBuf>,
    system_lang: Lang,
    pub phase: Phase,
    pub label: Option<String>,
    pub said: Option<String>,
    pub note: Option<String>,
    platform: Platform,
    /// Where `rustfall` is, and its environment (the app's, plus keys).
    brain_exe: Option<PathBuf>,
    env: Vec<(String, String)>,
    brain: Arc<Mutex<Option<Brain>>>,
    running: Option<Running>,
    /// A task typed while no session was open: sent once one is.
    pending: Option<String>,
    pub quit: bool,
    /// The talk key is held: the microphone records.
    pub listening: bool,
    /// The talk key was let go: waiting for the brain to transcribe.
    pub hearing: bool,
    /// The microphone level, 0 to 1 (set by the shell).
    pub level: f32,
    /// Push-to-talk chunks from the microphone thread.
    audio_tx: Sender<Vec<u8>>,
    audio_rx: Receiver<Vec<u8>>,
    /// Audio said before the session was open, and whether the key was let go.
    pending_audio: Vec<Vec<u8>>,
    pending_end: bool,
    pub granted: Granted,
    /// The talk shortcut that suits this Mac (⌃⇧Space where macOS holds ⌃Space).
    pub talk_auto: Shortcut,
    pub said_at: Option<Instant>,
    /// The last task's title (a spoken task shows what was heard).
    pub task: Option<String>,
    /// Where API keys are kept (the Keychain on the Mac).
    keys: Box<dyn KeyStore>,
}

/// How long the overlay keeps a reply on screen.
const SAID_FOR: Duration = Duration::from_secs(8);

impl App {
    pub fn new(
        settings: Settings,
        settings_path: Option<PathBuf>,
        system_lang: Lang,
        platform: Platform,
        brain_exe: Option<PathBuf>,
        env: Vec<(String, String)>,
    ) -> App {
        let (audio_tx, audio_rx) = channel();
        App {
            settings,
            settings_path,
            system_lang,
            phase: Phase::Off,
            label: None,
            said: None,
            note: None,
            platform,
            brain_exe,
            env,
            brain: Arc::new(Mutex::new(None)),
            running: None,
            pending: None,
            quit: false,
            listening: false,
            hearing: false,
            level: 0.0,
            audio_tx,
            audio_rx,
            pending_audio: Vec::new(),
            pending_end: false,
            granted: Granted::all(),
            talk_auto: shortcut::TALK,
            said_at: None,
            task: None,
            keys: Box::new(MemStore::default()),
        }
    }

    /// Keep API keys in `keys` (the Keychain) instead of memory.
    pub fn with_keys(mut self, keys: Box<dyn KeyStore>) -> App {
        self.keys = keys;
        self
    }

    /// Whether the chosen provider's key is saved (shown in the menu).
    pub fn key_saved(&self) -> bool {
        self.key_saved_for(&self.settings.vendor)
    }

    pub fn key_saved_for(&self, vendor: &str) -> bool {
        crate::settings::provider(vendor)
            .key_env
            .is_some_and(|k| self.keys.has(k))
    }

    pub fn lang(&self) -> Lang {
        self.settings.language.resolve(self.system_lang)
    }

    pub fn text(&self, key: Text) -> &'static str {
        t(key, self.lang())
    }

    fn save(&mut self) {
        if let Some(p) = &self.settings_path
            && let Err(e) = self.settings.save(p)
        {
            self.note = Some(e);
        }
    }

    /// The first menu line.
    pub fn status_line(&self) -> String {
        if self.listening {
            return self.text(Text::Listening).into();
        }
        if self.hearing {
            return self.text(Text::Transcribing).into();
        }
        match &self.phase {
            Phase::Off => self.text(Text::StatusOff).into(),
            Phase::Starting => self.text(Text::StatusStarting).into(),
            Phase::Ready => self.text(Text::StatusReady).into(),
            Phase::Working => match &self.label {
                Some(l) => format!("{} {l}", self.text(Text::StatusWorking)),
                None => self.text(Text::StatusWorking).into(),
            },
            Phase::Stopped => self.text(Text::StatusStopped).into(),
            Phase::Failed(why) => format!("{}{why}", self.text(Text::StatusFailed)),
        }
    }

    /// Open a session (starting the brain first when the app runs its own).
    pub fn connect(&mut self) {
        self.close_session();
        // The environment wins; else the saved key. Only the keys these
        // settings need are read (each read can be a Keychain prompt).
        let from_env = |k: &str| {
            self.env
                .iter()
                .find(|(n, v)| n == k && !v.trim().is_empty())
                .map(|(_, v)| v.clone())
        };
        let mut keys = Vec::new();
        for k in self.settings.needed_keys() {
            if from_env(k).is_none()
                && let Some(v) = self.keys.read(k).filter(|v| !v.is_empty())
            {
                keys.push((k.to_string(), v));
            }
        }
        let lookup = |k: &str| from_env(k).or_else(|| keys.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()));
        if let Some(k) = self.settings.missing_key(&lookup) {
            self.phase = Phase::Failed(format!("{}{k}", self.text(Text::NeedsKey)));
            return;
        }
        let external = self.settings.brain_url.trim().to_string();
        let exe = self.brain_exe.clone();
        if external.is_empty() && exe.is_none() {
            self.phase = Phase::Failed(self.text(Text::NoBrain).into());
            return;
        }
        let mut env = self.env.clone();
        env.extend(self.settings.brain_env());
        env.extend(keys);
        let args = brain::serve_args(&self.settings);
        let mode = self.settings.effective_mode().mode();
        let private =
            (!self.settings.private_app.trim().is_empty()).then(|| self.settings.private_app.trim().to_string());
        let ui_language = self.lang().tag().to_string();
        let slot = self.brain.clone();
        let factory = (self.platform)();
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        self.phase = Phase::Starting;
        std::thread::spawn(move || {
            let url = if external.is_empty() {
                let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
                if !guard.as_mut().is_some_and(Brain::alive) {
                    *guard = None;
                    let exe = exe.expect("checked above");
                    match brain::start(&exe, &args, &env, Duration::from_secs(30)) {
                        Ok(b) => *guard = Some(b),
                        Err(e) => {
                            let _ = ev_tx.send(Event::Ended {
                                stopped: false,
                                error: Some(e),
                            });
                            return;
                        }
                    }
                }
                guard.as_ref().map(Brain::url).unwrap_or_default()
            } else {
                external
            };
            let (backends, target, monitor) = match factory(mode, private.as_deref()) {
                Ok(b) => b,
                Err(e) => {
                    let _ = ev_tx.send(Event::Ended {
                        stopped: false,
                        error: Some(e),
                    });
                    return;
                }
            };
            let spec = Spec {
                url,
                client_name: freefall_macos::CLIENT_NAME.into(),
                mode,
                private: private.zip(target),
                ui_language,
            };
            worker::run(spec, backends, monitor, cmd_rx, ev_tx);
        });
        self.running = Some(Running {
            cmds: cmd_tx,
            events: ev_rx,
        });
    }

    fn connected(&self) -> bool {
        self.running.is_some() && matches!(self.phase, Phase::Ready | Phase::Working)
    }

    fn send(&self, cmd: Cmd) {
        if let Some(r) = &self.running {
            let _ = r.cmds.send(cmd);
        }
    }

    /// The hold-to-talk shortcut in use.
    pub fn talk_shortcut(&self) -> Shortcut {
        Shortcut::parse(&self.settings.talk).unwrap_or(self.talk_auto)
    }

    /// Where the microphone thread sends push-to-talk chunks.
    pub fn audio_sink(&self) -> Sender<Vec<u8>> {
        self.audio_tx.clone()
    }

    /// The talk key went down. Returns whether the shell should record:
    /// not without microphone access or a way to reach the brain.
    pub fn talk_start(&mut self) -> bool {
        if !self.granted.microphone {
            self.note = Some(self.text(Text::NoMic).into());
            return false;
        }
        while self.audio_rx.try_recv().is_ok() {}
        self.pending_audio.clear();
        self.pending_end = false;
        if self.running.is_none() || !matches!(self.phase, Phase::Starting | Phase::Ready | Phase::Working) {
            self.connect();
            if matches!(self.phase, Phase::Failed(_)) {
                return false;
            }
        }
        self.note = None;
        self.listening = true;
        self.hearing = false;
        true
    }

    /// The talk key went up (after the shell stopped the microphone and
    /// sent its last chunk): the brain transcribes what it got.
    pub fn talk_end(&mut self) {
        if !self.listening {
            return;
        }
        self.listening = false;
        self.level = 0.0;
        self.forward_audio();
        if self.connected() {
            self.send(Cmd::AudioEnd);
        } else {
            self.pending_end = true;
        }
        self.hearing = true;
    }

    /// The microphone failed to start: nothing is sent.
    pub fn talk_failed(&mut self, why: &str) {
        self.listening = false;
        self.level = 0.0;
        self.pending_audio.clear();
        self.note = Some(format!("{}{why}", self.text(Text::MicFailed)));
    }

    fn forward_audio(&mut self) {
        while let Ok(chunk) = self.audio_rx.try_recv() {
            if self.connected() {
                self.send(Cmd::Audio(chunk));
            } else {
                self.pending_audio.push(chunk);
            }
        }
    }

    /// The overlay's text, or None to hide it.
    pub fn overlay(&self, now: Instant) -> Option<String> {
        if self.listening {
            return Some(format!("{}  {}", voice::meter(self.level), self.text(Text::Listening)));
        }
        if self.hearing {
            return Some(self.text(Text::Transcribing).into());
        }
        if self.phase == Phase::Working {
            return Some(self.status_line());
        }
        match (&self.said, self.said_at) {
            (Some(s), Some(at)) if now.saturating_duration_since(at) < SAID_FOR => Some(short(s)),
            _ => None,
        }
    }

    /// The permission guide on first launch, if anything is missing.
    pub fn onboarding(&mut self) -> Option<Ask> {
        if self.settings.onboarded {
            return None;
        }
        self.settings.onboarded = true;
        self.save();
        let missing = self.granted.missing(&self.settings);
        (!missing.is_empty()).then_some(Ask::Setup(missing))
    }

    fn close_session(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.cmds.send(Cmd::Close);
        }
    }

    /// Settings that the brain was started with changed: stop it, so the
    /// next session starts it again with the new model and address.
    fn restart_brain(&mut self) {
        self.close_session();
        if let Ok(mut g) = self.brain.lock() {
            *g = None;
        }
        self.phase = Phase::Off;
    }

    /// The user typed a task.
    pub fn submit(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        match (&self.running, &self.phase) {
            (Some(r), Phase::Ready | Phase::Working) => {
                let _ = r.cmds.send(Cmd::Text(text.to_string()));
                self.phase = Phase::Working;
                self.label = None;
            }
            (Some(_), Phase::Starting) => self.pending = Some(text.to_string()),
            _ => {
                self.pending = Some(text.to_string());
                self.connect();
            }
        }
    }

    /// Apply a menu command. Returns what the shell must ask the user, if anything.
    pub fn act(&mut self, action: Action) -> Option<Ask> {
        match action {
            Action::NewTask => return Some(Ask::Task),
            Action::Stop => {
                if let Some(r) = &self.running {
                    let _ = r.cmds.send(Cmd::Stop);
                }
            }
            Action::Reconnect => self.connect(),
            Action::SetMode(m) => {
                self.settings.mode = m;
                self.save();
                self.close_session();
                self.phase = Phase::Off;
            }
            Action::ShareScreen => {
                self.settings.private_app.clear();
                self.save();
                self.close_session();
                self.phase = Phase::Off;
            }
            Action::ShareApp => {
                return Some(Ask::App {
                    current: self.settings.private_app.clone(),
                });
            }
            Action::SetVendor(v) => {
                if self.settings.vendor != v {
                    self.settings.vendor = v.into();
                    self.save();
                    self.restart_brain();
                }
            }
            Action::ChooseModel => {
                return Some(Ask::Model {
                    current: self.settings.model(),
                });
            }
            Action::ChooseBaseUrl => {
                return Some(Ask::BaseUrl {
                    current: self.settings.base_url().unwrap_or_default().to_string(),
                });
            }
            Action::SetLanguage(l) => {
                // Takes effect at once: the shell redraws the menu; the brain
                // gets it with the next session.
                self.settings.language = l;
                self.save();
            }
            Action::SetTalk(s) => {
                self.settings.talk = s.map(Shortcut::combo).unwrap_or_default();
                self.save();
            }
            Action::ChooseSpeech => {
                return Some(Ask::Speech {
                    current: self.settings.stt.clone(),
                });
            }
            Action::ChooseKey => {
                return self.settings.provider().key_env.map(|account| Ask::Key { account });
            }
            Action::OpenSettings => return Some(Ask::Settings(Box::new(Form::from_settings(&self.settings)))),
            Action::OpenPermission(p) => return Some(Ask::Permission(p)),
            Action::Setup => return Some(Ask::Setup(self.granted.missing(&self.settings))),
            Action::Quit => {
                self.close_session();
                if let Ok(mut g) = self.brain.lock() {
                    *g = None;
                }
                self.quit = true;
            }
        }
        None
    }

    /// The user answered an [`Ask`]. Err is a text to show (bad input).
    pub fn answer(&mut self, ask: &Ask, value: &str) -> Result<(), &'static str> {
        match ask {
            Ask::Task => self.submit(value),
            Ask::App { .. } => {
                self.settings.private_app = value.trim().to_string();
                self.save();
                self.close_session();
                self.phase = Phase::Off;
            }
            Ask::Model { .. } => {
                self.settings.set_model(value).map_err(|k| self.text(k))?;
                self.save();
                self.restart_brain();
            }
            Ask::BaseUrl { .. } => {
                self.settings.set_base_url(value).map_err(|k| self.text(k))?;
                self.save();
                self.restart_brain();
            }
            Ask::Speech { .. } => {
                self.settings.stt = crate::settings::check_stt(value).map_err(|k| self.text(k))?;
                self.save();
                self.restart_brain();
            }
            Ask::Key { account } => {
                let key = keystore::check_key(value).map_err(|k| self.text(k))?;
                let saved = if key.is_empty() {
                    self.keys.delete(account)
                } else {
                    self.keys.save(account, &key)
                };
                if let Err(e) = saved {
                    self.note = Some(format!("{}{e}", self.text(Text::KeyFailed)));
                    return Err(self.text(Text::KeyFailed));
                }
                self.note = None;
                self.restart_brain();
            }
            Ask::Permission(_) | Ask::Setup(_) | Ask::Settings(_) => {}
        }
        Ok(())
    }

    /// The settings window's Save: check every field, then apply them all
    /// (or none). Err is the text to show for the first bad field.
    pub fn apply_form(&mut self, f: &Form) -> Result<(), &'static str> {
        let mut next = self.settings.clone();
        next.vendor = f.vendor.to_string();
        next.set_model(&f.model).map_err(|k| self.text(k))?;
        if f.has_base_url() {
            next.set_base_url(&f.base_url).map_err(|k| self.text(k))?;
        }
        next.stt = crate::settings::check_stt(&f.stt).map_err(|k| self.text(k))?;
        next.talk = f.talk.map(Shortcut::combo).unwrap_or_default();
        next.language = f.language;
        next.mode = f.mode;
        next.private_app = f.share_app.trim().to_string();
        let key = keystore::check_key(&f.key).map_err(|k| self.text(k))?;
        if let Some(account) = f.key_env() {
            let saved = if f.remove_key {
                self.keys.delete(account)
            } else if !key.is_empty() {
                self.keys.save(account, &key)
            } else {
                Ok(())
            };
            if let Err(e) = saved {
                self.note = Some(format!("{}{e}", self.text(Text::KeyFailed)));
                return Err(self.text(Text::KeyFailed));
            }
        }
        let brain_changed = next.provider_spec() != self.settings.provider_spec()
            || next.brain_env() != self.settings.brain_env()
            || next.stt != self.settings.stt
            || !key.is_empty()
            || f.remove_key;
        let session_changed =
            next.effective_mode() != self.settings.effective_mode() || next.private_app != self.settings.private_app;
        self.settings = next;
        self.save();
        if brain_changed {
            self.restart_brain();
        } else if session_changed {
            self.close_session();
            self.phase = Phase::Off;
        }
        Ok(())
    }

    /// Take in what the session reported. Returns true when anything changed.
    pub fn tick(&mut self) -> bool {
        self.forward_audio();
        let Some(r) = &self.running else { return false };
        let mut events = Vec::new();
        while let Ok(e) = r.events.try_recv() {
            events.push(e);
        }
        let changed = !events.is_empty();
        for e in events {
            self.on_event(e);
        }
        changed
    }

    fn on_event(&mut self, e: Event) {
        match e {
            Event::Connected { .. } => {
                self.phase = Phase::Ready;
                for chunk in std::mem::take(&mut self.pending_audio) {
                    self.send(Cmd::Audio(chunk));
                }
                if std::mem::take(&mut self.pending_end) {
                    self.send(Cmd::AudioEnd);
                }
                if let (Some(text), Some(r)) = (self.pending.take(), &self.running) {
                    let _ = r.cmds.send(Cmd::Text(text));
                    self.phase = Phase::Working;
                }
            }
            Event::Label(l) => self.label = Some(l),
            Event::Said(s) => {
                self.said = Some(s);
                self.said_at = Some(Instant::now());
            }
            Event::Task { state, title } => {
                self.hearing = false;
                self.task = Some(title);
                self.phase = match state.as_str() {
                    "active" | "queued" => Phase::Working,
                    _ => Phase::Ready,
                };
                if self.phase == Phase::Ready {
                    self.label = None;
                }
            }
            Event::BrainError(m) => {
                self.hearing = false;
                self.note = Some(m);
            }
            Event::Ended { stopped, error } => {
                self.running = None;
                self.pending = None;
                self.pending_audio.clear();
                self.pending_end = false;
                self.listening = false;
                self.hearing = false;
                self.phase = match (stopped, error) {
                    (true, _) => Phase::Stopped,
                    (false, Some(e)) => Phase::Failed(e),
                    (false, None) => Phase::Off,
                };
            }
        }
    }
}

/// One overlay line: a long reply is cut with an ellipsis.
fn short(s: &str) -> String {
    const MAX: usize = 120;
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX {
        line
    } else {
        line.chars().take(MAX - 1).collect::<String>() + "…"
    }
}

/// The menu for the current state, in the current language.
pub fn menu(app: &App) -> Vec<Item> {
    let tx = |k| app.text(k);
    let s = &app.settings;
    let mut items = vec![Item::label(app.status_line())];
    if let Some(said) = &app.said {
        items.push(Item::label(format!("{}{said}", tx(Text::LastReply))));
    }
    if let Some(note) = &app.note {
        items.push(Item::label(note.clone()));
    }
    items.push(Item::separator());
    items.push(Item::action(tx(Text::NewTask), Action::NewTask));
    if app.phase == Phase::Working {
        items.push(Item::action(tx(Text::StopTask), Action::Stop));
    }
    if matches!(app.phase, Phase::Off | Phase::Stopped | Phase::Failed(_)) {
        items.push(Item::action(tx(Text::Reconnect), Action::Reconnect));
    }
    items.push(Item::separator());
    let mode = s.effective_mode();
    items.push(Item::submenu(
        tx(Text::ModeMenu),
        vec![
            Item::check(
                tx(Text::ModeDryRun),
                Action::SetMode(AppMode::DryRun),
                mode == AppMode::DryRun,
            ),
            Item::check(
                tx(Text::ModeGuide),
                Action::SetMode(AppMode::Guide),
                mode == AppMode::Guide,
            ),
            Item::check(
                tx(Text::ModeBackground),
                Action::SetMode(AppMode::Background),
                mode == AppMode::Background,
            ),
        ],
    ));
    let shared = s.private_app.trim();
    items.push(Item::submenu(
        tx(Text::ShareMenu),
        vec![
            Item::check(tx(Text::ShareScreen), Action::ShareScreen, shared.is_empty()),
            Item::check(
                if shared.is_empty() {
                    tx(Text::ShareApp).to_string()
                } else {
                    format!("{} ({shared})", tx(Text::ShareApp).trim_end_matches('…'))
                },
                Action::ShareApp,
                !shared.is_empty(),
            ),
        ],
    ));
    let mut models = vec![Item::label(tx(Text::LocalModels))];
    for p in PROVIDERS.iter().filter(|p| p.local) {
        models.push(Item::check(p.name, Action::SetVendor(p.vendor), s.vendor == p.vendor));
    }
    models.push(Item::separator());
    models.push(Item::label(tx(Text::CloudModels)));
    for p in PROVIDERS.iter().filter(|p| !p.local) {
        models.push(Item::check(p.name, Action::SetVendor(p.vendor), s.vendor == p.vendor));
    }
    models.push(Item::separator());
    models.push(Item::action(
        format!("{} ({})", tx(Text::ModelChoose), s.model()),
        Action::ChooseModel,
    ));
    if s.provider().default_base_url.is_some() {
        let url = s.base_url().or(s.provider().default_base_url).unwrap_or_default();
        models.push(Item::action(
            format!("{} ({url})", tx(Text::BaseUrlChoose)),
            Action::ChooseBaseUrl,
        ));
    }
    if s.provider().key_env.is_some() {
        let state = if app.key_saved() {
            tx(Text::KeySaved)
        } else {
            tx(Text::KeyNone)
        };
        models.push(Item::action(
            format!("{} ({state})", tx(Text::KeyChoose)),
            Action::ChooseKey,
        ));
    }
    items.push(Item::submenu(
        format!("{}: {}", tx(Text::ModelMenu), s.provider_spec()),
        models,
    ));
    items.push(Item::submenu(
        tx(Text::LanguageMenu),
        vec![
            Item::check(
                tx(Text::LanguageSystem),
                Action::SetLanguage(LangChoice::System),
                s.language == LangChoice::System,
            ),
            Item::check(
                tx(Text::LanguageEn),
                Action::SetLanguage(LangChoice::En),
                s.language == LangChoice::En,
            ),
            Item::check(
                tx(Text::LanguageZh),
                Action::SetLanguage(LangChoice::ZhHans),
                s.language == LangChoice::ZhHans,
            ),
        ],
    ));
    let talk = app.talk_shortcut();
    let chosen = Shortcut::parse(&s.talk);
    let mut voice_items = vec![Item::label(format!("{}: {}", tx(Text::TalkKey), talk.display()))];
    voice_items.push(Item::check(
        format!("{} ({})", tx(Text::TalkAuto), app.talk_auto.display()),
        Action::SetTalk(None),
        chosen.is_none(),
    ));
    for sc in [shortcut::TALK, shortcut::TALK_FALLBACK] {
        voice_items.push(Item::check(sc.display(), Action::SetTalk(Some(sc)), chosen == Some(sc)));
    }
    voice_items.push(Item::separator());
    voice_items.push(Item::label(format!(
        "{}{}",
        tx(Text::OpenBoxKey),
        shortcut::OPEN_BOX.display()
    )));
    let stt = if s.stt.trim().is_empty() {
        tx(Text::SpeechDefault).to_string()
    } else {
        s.stt.clone()
    };
    voice_items.push(Item::action(
        format!("{} ({stt})", tx(Text::SpeechChoose)),
        Action::ChooseSpeech,
    ));
    items.push(Item::submenu(tx(Text::VoiceMenu), voice_items));
    let needed = crate::permissions::needed(s);
    let mut perms: Vec<Item> = Permission::ALL
        .into_iter()
        .filter(|p| needed.contains(p))
        .map(|p| Item::check(tx(p.name()), Action::OpenPermission(p), app.granted.has(p)))
        .collect();
    perms.push(Item::separator());
    perms.push(Item::action(tx(Text::SetupMenu), Action::Setup));
    items.push(Item::submenu(tx(Text::PermissionsMenu), perms));
    items.push(Item::action(tx(Text::SettingsMenu), Action::OpenSettings));
    items.push(Item::separator());
    items.push(Item::label(tx(Text::Disclosure)));
    items.push(Item::action(tx(Text::Quit), Action::Quit));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::fakes;

    fn fake_platform() -> Platform {
        Box::new(|| {
            Box::new(|_mode, private| {
                let target = private.map(|_| freefall_client_core::runner::FAKE_TARGET);
                let monitor: UserMonitor = Box::new(Vec::new);
                Ok((fakes::backends(target).0, target, monitor))
            })
        })
    }

    fn app(lang: Lang) -> App {
        App::new(Settings::default(), None, lang, fake_platform(), None, Vec::new())
    }

    fn titles(items: &[Item]) -> Vec<String> {
        items.iter().map(|i| i.title.clone()).collect()
    }

    #[test]
    fn the_language_switch_redraws_everything_at_once() {
        let mut a = app(Lang::En);
        let en = menu(&a);
        assert_eq!(en[0].title, "Not connected");
        assert!(titles(&en).contains(&"Quit Freefall".to_string()));
        assert_eq!(a.act(Action::SetLanguage(LangChoice::ZhHans)), None);
        let zh = menu(&a);
        assert_eq!(zh[0].title, "未连接");
        assert!(titles(&zh).contains(&"退出 Freefall".to_string()));
        let lang = zh.iter().find(|i| i.title == "语言").unwrap();
        assert!(lang.children.iter().find(|c| c.title == "中文").unwrap().checked);
        // Following the system picks Chinese on a Chinese system.
        let b = app(Lang::ZhHans);
        assert_eq!(menu(&b)[0].title, "未连接");
        assert_eq!(b.lang().tag(), "zh-Hans");
    }

    #[test]
    fn models_menu_offers_every_local_server_and_any_model() {
        let mut a = app(Lang::En);
        let m = menu(&a);
        let models = m.iter().find(|i| i.title.starts_with("Model: ")).unwrap();
        assert_eq!(models.title, "Model: ollama:qwen2.5vl:7b");
        let names = titles(&models.children);
        for n in ["Ollama", "LM Studio", "vLLM", "OpenAI-compatible server", "OpenRouter"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
        a.act(Action::SetVendor("lmstudio"));
        let ask = a.act(Action::ChooseModel).unwrap();
        assert_eq!(
            a.answer(&ask, "--evil"),
            Err("The model name can not be empty, start with \"-\" or contain spaces.")
        );
        a.answer(&ask, "qwen3-vl-8b").unwrap();
        let ask = a.act(Action::ChooseBaseUrl).unwrap();
        assert_eq!(ask, Ask::BaseUrl { current: String::new() });
        a.answer(&ask, "http://127.0.0.1:4321/v1").unwrap();
        let m = menu(&a);
        let models = m.iter().find(|i| i.title.starts_with("Model: ")).unwrap();
        assert_eq!(models.title, "Model: lmstudio:qwen3-vl-8b");
        assert!(
            titles(&models.children)
                .iter()
                .any(|t| t.contains("http://127.0.0.1:4321/v1"))
        );
        assert!(models.children.iter().find(|c| c.title == "LM Studio").unwrap().checked);
    }

    #[test]
    fn problems_show_in_the_status_line() {
        let mut a = app(Lang::ZhHans);
        a.connect();
        assert_eq!(
            a.phase,
            Phase::Failed("没有找到 Rustfall 大脑（已在应用内和 PATH 中查找）。".into())
        );
        a.act(Action::SetVendor("anthropic"));
        a.connect();
        assert!(a.status_line().contains("ANTHROPIC_API_KEY"), "{}", a.status_line());
        let m = menu(&a);
        assert!(titles(&m).contains(&"重新连接".to_string()));
    }

    #[test]
    fn modes_and_sharing() {
        let mut a = app(Lang::En);
        a.act(Action::SetMode(AppMode::Background));
        let mode_of = |a: &App| {
            let m = menu(a);
            let modes = m.iter().find(|i| i.title == "Mode").unwrap().clone();
            modes.children.iter().find(|c| c.checked).unwrap().title.clone()
        };
        assert!(mode_of(&a).starts_with("Dry run"), "background needs one shared app");
        let ask = a.act(Action::ShareApp).unwrap();
        a.answer(&ask, "TextEdit").unwrap();
        assert!(mode_of(&a).starts_with("Background"));
        let m = menu(&a);
        let share = m.iter().find(|i| i.title == "Share").unwrap();
        assert_eq!(share.children[1].title, "Only one app (TextEdit)");
        a.act(Action::ShareScreen);
        assert!(mode_of(&a).starts_with("Dry run"));
        a.act(Action::Quit);
        assert!(a.quit);
    }

    #[test]
    fn voice_and_permission_menus() {
        let mut a = app(Lang::ZhHans);
        a.talk_auto = shortcut::TALK_FALLBACK; // macOS holds ⌃Space here
        assert_eq!(a.talk_shortcut(), shortcut::TALK_FALLBACK);
        let m = menu(&a);
        let voice = m.iter().find(|i| i.title == "语音").unwrap();
        assert_eq!(voice.children[0].title, "按住说话: ⌃⇧Space");
        assert!(voice.children[1].checked, "automatic by default");
        a.act(Action::SetTalk(Some(shortcut::TALK)));
        assert_eq!(a.settings.talk, "ctrl+space");
        assert_eq!(a.talk_shortcut(), shortcut::TALK);
        let ask = a.act(Action::ChooseSpeech).unwrap();
        assert_eq!(a.answer(&ask, "-x"), Err("语音模型不能以“-”开头，也不能包含空格。"));
        a.answer(&ask, "whisper-local:base").unwrap();
        assert_eq!(
            brain::serve_args(&a.settings)[8..],
            ["--stt".to_string(), "whisper-local:base".to_string()]
        );
        a.answer(&ask, "").unwrap();
        assert!(!brain::serve_args(&a.settings).contains(&"--stt".to_string()));

        a.granted = Granted {
            screen: true,
            ..Default::default()
        };
        let m = menu(&a);
        let perms = m.iter().find(|i| i.title == "权限").unwrap();
        let shown: Vec<(&str, bool)> = perms.children[..2]
            .iter()
            .map(|c| (c.title.as_str(), c.checked))
            .collect();
        assert_eq!(shown, [("屏幕录制", true), ("麦克风", false)]);
        assert_eq!(
            a.act(Action::OpenPermission(Permission::Microphone)),
            Some(Ask::Permission(Permission::Microphone))
        );
        assert_eq!(a.act(Action::Setup), Some(Ask::Setup(vec![Permission::Microphone])));
        // The guide comes once, on first launch.
        assert_eq!(a.onboarding(), Some(Ask::Setup(vec![Permission::Microphone])));
        assert_eq!(a.onboarding(), None);
    }

    #[test]
    fn keys_are_saved_and_given_to_the_brain_only() {
        let mut a = app(Lang::En);
        a.act(Action::SetVendor("openai"));
        a.connect();
        assert!(a.status_line().contains("Add the API key"), "{}", a.status_line());
        let item = |a: &App| {
            let m = menu(a);
            let models = m.iter().find(|i| i.title.starts_with("Model: ")).unwrap().clone();
            models
                .children
                .iter()
                .find(|c| c.title.starts_with("API Key"))
                .unwrap()
                .title
                .clone()
        };
        assert_eq!(item(&a), "API Key… (not set)");
        let ask = a.act(Action::ChooseKey).unwrap();
        assert_eq!(
            ask,
            Ask::Key {
                account: "OPENAI_API_KEY"
            }
        );
        assert_eq!(
            a.answer(&ask, "sk with space"),
            Err("A key is one line with no spaces.")
        );
        a.answer(&ask, " sk-test-0000 ").unwrap();
        assert_eq!(item(&a), "API Key… (saved)");
        assert_eq!(a.keys.read("OPENAI_API_KEY").as_deref(), Some("sk-test-0000"));
        // Saved, the key no longer blocks; the brain is still missing here.
        a.connect();
        assert_eq!(a.phase, Phase::Failed(a.text(Text::NoBrain).into()));
        a.answer(&ask, "").unwrap();
        assert_eq!(item(&a), "API Key… (not set)");
        // Local servers have no key item.
        a.act(Action::SetVendor("ollama"));
        assert_eq!(a.act(Action::ChooseKey), None);
    }

    #[test]
    fn the_settings_window_applies_all_fields_or_none() {
        let mut a = app(Lang::En);
        let Some(Ask::Settings(mut f)) = a.act(Action::OpenSettings) else {
            panic!("no form")
        };
        f.switch_vendor(&a.settings, "lmstudio");
        f.model = "qwen3-vl-8b".into();
        f.base_url = "ftp://nope".into();
        f.language = LangChoice::ZhHans;
        assert_eq!(
            a.apply_form(&f),
            Err("The address must start with http:// or https://.")
        );
        assert_eq!(a.settings, Settings::default(), "nothing applied");
        f.base_url = "http://127.0.0.1:4321/v1".into();
        f.talk = Some(shortcut::TALK_FALLBACK);
        f.stt = "whisper-local:base".into();
        f.share_app = " TextEdit ".into();
        f.mode = AppMode::Background;
        a.apply_form(&f).unwrap();
        assert_eq!(a.settings.provider_spec(), "lmstudio:qwen3-vl-8b");
        assert_eq!(a.settings.base_url(), Some("http://127.0.0.1:4321/v1"));
        assert_eq!(a.settings.talk, "ctrl+shift+space");
        assert_eq!(a.settings.private_app, "TextEdit");
        assert_eq!(a.settings.effective_mode(), AppMode::Background);
        assert_eq!(a.lang(), Lang::ZhHans);
        let mut f = Form::from_settings(&a.settings);
        f.switch_vendor(&a.settings, "anthropic");
        f.key = "sk-ant-test".into();
        a.apply_form(&f).unwrap();
        assert!(a.key_saved());
        let mut f = Form::from_settings(&a.settings);
        f.remove_key = true;
        a.apply_form(&f).unwrap();
        assert!(!a.key_saved());
        assert!(titles(&menu(&a)).contains(&"设置…".to_string()));
    }

    #[test]
    fn talking_needs_the_microphone_and_the_overlay_follows() {
        let mut a = app(Lang::En);
        a.granted.microphone = false;
        assert!(!a.talk_start());
        assert!(a.note.as_deref().unwrap().starts_with("No microphone access"));
        a.granted.microphone = true;
        // No brain to start: nothing is recorded.
        assert!(!a.talk_start());
        assert!(!a.listening);
        let now = Instant::now();
        assert_eq!(a.overlay(now), None);
        a.listening = true;
        a.level = 0.6;
        assert_eq!(a.overlay(now).unwrap(), "▮▮▮▯▯  Listening… let go to send");
        assert_eq!(a.status_line(), "Listening… let go to send");
        a.talk_end();
        assert!(a.hearing && !a.listening);
        assert_eq!(a.overlay(now).unwrap(), "Transcribing…");
        a.on_event(Event::Task {
            state: "done".into(),
            title: "open notes".into(),
        });
        assert!(!a.hearing);
        a.on_event(Event::Said("Notes is open.".into()));
        assert_eq!(a.overlay(Instant::now()).unwrap(), "Notes is open.");
        assert_eq!(a.overlay(Instant::now() + SAID_FOR), None);
        a.on_event(Event::Said(format!("{}\nend", "x".repeat(200))));
        let long = a.overlay(Instant::now()).unwrap();
        assert_eq!(long.chars().count(), 120);
        assert!(long.ends_with('…') && !long.contains('\n'));
        a.talk_failed("no input device");
        assert_eq!(a.note.as_deref(), Some("The microphone did not start: no input device"));
    }

    /// One second of a loud 440 Hz triangle wave, in 40 ms chunks.
    #[cfg(unix)]
    fn speech_chunks() -> Vec<Vec<u8>> {
        let mut talk = voice::Talk::new(48_000.0);
        let samples: Vec<f32> = (0..48_000)
            .map(|i| {
                let phase = (i as f32 * 440.0 / 48_000.0).fract();
                (if phase < 0.5 {
                    phase * 4.0 - 1.0
                } else {
                    3.0 - phase * 4.0
                }) * 0.5
            })
            .collect();
        let mut chunks = Vec::new();
        for part in samples.chunks(4800) {
            chunks.extend(talk.feed(part));
        }
        chunks.extend(talk.finish());
        chunks
    }

    #[cfg(unix)]
    #[test]
    fn push_to_talk_runs_a_spoken_task_end_to_end_against_rustfall() {
        let Some(exe) = std::env::var_os("RUSTFALL_BIN").map(PathBuf::from) else {
            eprintln!("RUSTFALL_BIN not set: skipped");
            return;
        };
        let settings = Settings {
            vendor: "fake".into(),
            stt: "fake:search".into(), // the brain "hears" this
            ..Default::default()
        };
        let env: Vec<(String, String)> = std::env::vars().collect();
        let mut a = App::new(settings, None, Lang::En, fake_platform(), Some(exe), env);
        // The key goes down before the brain runs: the audio waits for it.
        assert!(a.talk_start());
        assert_eq!(a.phase, Phase::Starting);
        let sink = a.audio_sink();
        for c in speech_chunks() {
            sink.send(c).unwrap();
        }
        a.talk_end();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) && a.task.is_none() {
            a.tick();
            if let Phase::Failed(e) = &a.phase {
                panic!("{e}");
            }
            assert_eq!(a.note, None);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(a.task.as_deref(), Some("search"));
        assert!(!a.hearing);
        a.act(Action::Quit);
    }

    #[cfg(unix)]
    #[test]
    fn a_task_runs_end_to_end_against_rustfall() {
        // Needs the Rustfall binary (make e2e-rustfall builds it).
        let Some(exe) = std::env::var_os("RUSTFALL_BIN").map(PathBuf::from) else {
            eprintln!("RUSTFALL_BIN not set: skipped");
            return;
        };
        let settings = Settings {
            vendor: "fake".into(),
            ..Default::default()
        };
        let env: Vec<(String, String)> = std::env::vars().collect();
        let mut a = App::new(settings, None, Lang::ZhHans, fake_platform(), Some(exe), env);
        a.submit("open notes and write hello");
        assert_eq!(a.phase, Phase::Starting);
        let start = std::time::Instant::now();
        let mut saw_working = false;
        while start.elapsed() < Duration::from_secs(60) {
            a.tick();
            saw_working |= a.phase == Phase::Working;
            if saw_working && a.phase == Phase::Ready {
                break;
            }
            if let Phase::Failed(e) = &a.phase {
                panic!("{e}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_working && a.phase == Phase::Ready, "{:?}", a.phase);
        a.act(Action::Quit);
    }
}
