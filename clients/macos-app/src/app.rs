//! The app's state and the menu built from it. Pure apart from the threads
//! it starts, so the whole flow (settings, language switch, brain start,
//! session events) is tested on any OS with fake backends and a fake brain.
//!
//! The menu-bar shell (`mac`) only draws [`menu`] and calls [`App::act`] /
//! [`App::submit`]; a timer calls [`App::tick`] to take in session events.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_client_core::session::UserMonitor;

use crate::brain::{self, Brain};
use crate::i18n::{Lang, LangChoice, Text, t};
use crate::settings::{AppMode, PROVIDERS, Settings};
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
    SetLanguage(LangChoice),
    Quit,
}

/// What the shell must ask the user for after an action (a text field).
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    Task,
    App { current: String },
    Model { current: String },
    BaseUrl { current: String },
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
}

impl App {
    pub fn new(
        settings: Settings,
        settings_path: Option<PathBuf>,
        system_lang: Lang,
        platform: Platform,
        brain_exe: Option<PathBuf>,
        env: Vec<(String, String)>,
    ) -> App {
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
        }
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
        let lookup = |k: &str| self.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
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
        }
        Ok(())
    }

    /// Take in what the session reported. Returns true when anything changed.
    pub fn tick(&mut self) -> bool {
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
                if let (Some(text), Some(r)) = (self.pending.take(), &self.running) {
                    let _ = r.cmds.send(Cmd::Text(text));
                    self.phase = Phase::Working;
                }
            }
            Event::Label(l) => self.label = Some(l),
            Event::Said(s) => self.said = Some(s),
            Event::Task { state, .. } => {
                self.phase = match state.as_str() {
                    "active" | "queued" => Phase::Working,
                    _ => Phase::Ready,
                };
                if self.phase == Phase::Ready {
                    self.label = None;
                }
            }
            Event::BrainError(m) => self.note = Some(m),
            Event::Ended { stopped, error } => {
                self.running = None;
                self.pending = None;
                self.phase = match (stopped, error) {
                    (true, _) => Phase::Stopped,
                    (false, Some(e)) => Phase::Failed(e),
                    (false, None) => Phase::Off,
                };
            }
        }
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
