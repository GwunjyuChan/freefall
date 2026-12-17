//! The settings window's content, pure: what each field shows, what each
//! pop-up offers, and switching the provider (the model and address fields
//! follow it). [`crate::app::App::apply_form`] checks every field and then
//! applies them all, or none.

use crate::i18n::{Lang, LangChoice, Text, t};
use crate::settings::{AppMode, PROVIDERS, Settings};
use crate::shortcut::{self, Shortcut};

#[derive(Debug, Clone, PartialEq)]
pub struct Form {
    pub vendor: &'static str,
    pub model: String,
    pub base_url: String,
    /// A key typed in the window; empty keeps the saved one.
    pub key: String,
    pub remove_key: bool,
    pub stt: String,
    /// None: picked for this Mac.
    pub talk: Option<Shortcut>,
    pub language: LangChoice,
    pub mode: AppMode,
    pub share_app: String,
}

pub const TALK_CHOICES: [Option<Shortcut>; 3] = [None, Some(shortcut::TALK), Some(shortcut::TALK_FALLBACK)];
pub const LANGUAGES: [LangChoice; 3] = [LangChoice::System, LangChoice::En, LangChoice::ZhHans];
pub const MODES: [AppMode; 3] = [AppMode::DryRun, AppMode::Guide, AppMode::Background];

impl Form {
    pub fn from_settings(s: &Settings) -> Form {
        Form {
            vendor: s.provider().vendor,
            model: s.model(),
            base_url: s.base_url().unwrap_or_default().to_string(),
            key: String::new(),
            remove_key: false,
            stt: s.stt.clone(),
            talk: Shortcut::parse(&s.talk),
            language: s.language,
            mode: s.mode,
            share_app: s.private_app.clone(),
        }
    }

    /// The provider pop-up changed: show that provider's model and address.
    pub fn switch_vendor(&mut self, s: &Settings, vendor: &'static str) {
        let mut other = s.clone();
        other.vendor = vendor.to_string();
        self.vendor = vendor;
        self.model = other.model();
        self.base_url = other.base_url().unwrap_or_default().to_string();
        self.key.clear();
        self.remove_key = false;
    }

    pub fn provider_index(&self) -> usize {
        PROVIDERS.iter().position(|p| p.vendor == self.vendor).unwrap_or(0)
    }

    /// Whether the address field applies (local servers have one).
    pub fn has_base_url(&self) -> bool {
        crate::settings::provider(self.vendor).default_base_url.is_some()
    }

    /// The key variable of the chosen provider, if it needs one.
    pub fn key_env(&self) -> Option<&'static str> {
        crate::settings::provider(self.vendor).key_env
    }
}

/// Labels for the pop-ups, in the window's language.
pub fn provider_labels() -> Vec<String> {
    PROVIDERS.iter().map(|p| p.name.to_string()).collect()
}

pub fn talk_labels(lang: Lang, auto: Shortcut) -> Vec<String> {
    TALK_CHOICES
        .iter()
        .map(|c| match c {
            None => format!("{} ({})", t(Text::TalkAuto, lang), auto.display()),
            Some(s) => s.display(),
        })
        .collect()
}

pub fn language_labels(lang: Lang) -> Vec<String> {
    [Text::LanguageSystem, Text::LanguageEn, Text::LanguageZh]
        .iter()
        .map(|k| t(*k, lang).to_string())
        .collect()
}

pub fn mode_labels(lang: Lang) -> Vec<String> {
    [Text::ModeDryRun, Text::ModeGuide, Text::ModeBackground]
        .iter()
        .map(|k| t(*k, lang).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_and_address_follow_the_provider() {
        let mut s = Settings {
            vendor: "lmstudio".into(),
            ..Default::default()
        };
        s.set_model("qwen3-vl-8b").unwrap();
        s.set_base_url("http://127.0.0.1:4321/v1").unwrap();
        s.vendor = "ollama".into();
        let mut f = Form::from_settings(&s);
        assert_eq!(
            (f.vendor, f.model.as_str(), f.base_url.as_str()),
            ("ollama", "qwen2.5vl:7b", "")
        );
        assert!(f.has_base_url() && f.key_env().is_none());
        f.key = "typed".into();
        f.switch_vendor(&s, "lmstudio");
        assert_eq!(f.model, "qwen3-vl-8b");
        assert_eq!(f.base_url, "http://127.0.0.1:4321/v1");
        assert_eq!(f.key, "", "a typed key never follows to another provider");
        f.switch_vendor(&s, "openai");
        assert_eq!(f.key_env(), Some("OPENAI_API_KEY"));
        assert!(!f.has_base_url());
        assert_eq!(
            f.provider_index(),
            PROVIDERS.iter().position(|p| p.vendor == "openai").unwrap()
        );
        assert_eq!(talk_labels(Lang::ZhHans, shortcut::TALK_FALLBACK)[0], "自动 (⌃⇧Space)");
        assert_eq!(language_labels(Lang::En).len(), LANGUAGES.len());
        assert_eq!(mode_labels(Lang::En).len(), MODES.len());
        assert_eq!(provider_labels().len(), PROVIDERS.len());
    }
}
