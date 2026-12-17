//! The app's two display languages, English and Simplified Chinese. Every
//! text the app shows is a [`Text`] key with both translations; switching
//! language rebuilds the menu at once, no restart. The default follows the
//! system language. The brain gets the same choice as `ui_language` in
//! session.create, so its errors and notices match.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-Hans")]
    ZhHans,
}

impl Lang {
    /// The BCP 47 tag sent to the brain.
    pub fn tag(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::ZhHans => "zh-Hans",
        }
    }

    /// The system's preferred language (AppleLanguages / AppleLocale or a
    /// POSIX locale such as `zh_CN.UTF-8`): Chinese for any `zh`, else English.
    pub fn from_locale(locale: &str) -> Lang {
        if locale.trim().to_ascii_lowercase().starts_with("zh") {
            Lang::ZhHans
        } else {
            Lang::En
        }
    }
}

/// The language setting: follow the system, or a fixed language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LangChoice {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-Hans")]
    ZhHans,
}

impl LangChoice {
    pub fn resolve(self, system: Lang) -> Lang {
        match self {
            LangChoice::System => system,
            LangChoice::En => Lang::En,
            LangChoice::ZhHans => Lang::ZhHans,
        }
    }
}

macro_rules! texts {
    ($($key:ident => $en:literal, $zh:literal;)*) => {
        /// Every text the app shows.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Text { $($key),* }

        impl Text {
            pub const ALL: &'static [Text] = &[$(Text::$key),*];

            pub fn get(self, lang: Lang) -> &'static str {
                match (self, lang) {
                    $((Text::$key, Lang::En) => $en,
                      (Text::$key, Lang::ZhHans) => $zh,)*
                }
            }
        }
    };
}

texts! {
    AppName => "Freefall", "Freefall";
    StatusOff => "Not connected", "未连接";
    StatusStarting => "Starting the brain…", "正在启动大脑…";
    StatusConnecting => "Connecting…", "正在连接…";
    StatusReady => "Ready", "就绪";
    StatusWorking => "Working…", "正在执行…";
    StatusStopped => "Stopped (Esc twice)", "已停止（按了两次 Esc）";
    StatusFailed => "Problem: ", "出错：";
    NewTask => "New Task…", "新任务…";
    NewTaskTitle => "What should Freefall do?", "要 Freefall 做什么？";
    NewTaskHint => "Describe the task in plain words.", "用一句话描述任务。";
    Send => "Send", "发送";
    Cancel => "Cancel", "取消";
    StopTask => "Stop", "停止";
    Reconnect => "Reconnect", "重新连接";
    LastReply => "Last reply: ", "最近回复：";
    ModeMenu => "Mode", "模式";
    ModeDryRun => "Dry run (shows the plan, acts on nothing)", "演练（只显示计划，不操作）";
    ModeGuide => "Guide (points and explains, never acts)", "指导（只指点讲解，不操作）";
    ModeBackground => "Background (acts in the shared app only)", "后台（只在共享的应用里操作）";
    ShareMenu => "Share", "共享";
    ShareScreen => "Full screen", "整个屏幕";
    ShareApp => "Only one app…", "只共享一个应用…";
    ShareAppTitle => "Which app may Freefall see?", "允许 Freefall 看哪个应用？";
    ShareAppHint => "App name, bundle id or pid:N. Only its windows are captured.", "应用名、Bundle ID 或 pid:N。只截取它的窗口。";
    ModelMenu => "Model", "模型";
    ModelChoose => "Choose Model…", "选择模型…";
    ModelTitle => "Model name", "模型名称";
    ModelHint => "Any model your provider serves, for example qwen2.5vl:7b. A vision model works best.", "填写服务商提供的任意模型，例如 qwen2.5vl:7b。最好用支持看图的模型。";
    BaseUrlChoose => "Server Address…", "服务地址…";
    BaseUrlTitle => "Server address", "服务地址";
    BaseUrlHint => "The provider's base URL, for example http://127.0.0.1:1234/v1.", "服务商的接口地址，例如 http://127.0.0.1:1234/v1。";
    LocalModels => "On this Mac", "本机模型";
    CloudModels => "Cloud", "云端模型";
    LanguageMenu => "Language", "语言";
    LanguageSystem => "Same as the system", "跟随系统";
    LanguageEn => "English", "English";
    LanguageZh => "中文", "中文";
    Quit => "Quit Freefall", "退出 Freefall";
    NeedsKey => "Add the API key (Model > API Key…): ", "请先添加 API 密钥（模型 > API 密钥…）：";
    BadModel => "The model name can not be empty, start with \"-\" or contain spaces.", "模型名称不能为空、不能以“-”开头，也不能包含空格。";
    BadUrl => "The address must start with http:// or https://.", "地址必须以 http:// 或 https:// 开头。";
    NoBrain => "No Rustfall brain found (looked in the app and on PATH).", "没有找到 Rustfall 大脑（已在应用内和 PATH 中查找）。";
    Disclosure => "Freefall sends what it sees to the brain and the model you chose. Press Esc twice to stop everything.", "Freefall 会把看到的画面发给大脑和你选的模型。按两次 Esc 可随时全部停止。";
    Listening => "Listening… let go to send", "正在听…松开即发送";
    Transcribing => "Transcribing…", "正在识别语音…";
    VoiceMenu => "Voice", "语音";
    TalkKey => "Hold to talk", "按住说话";
    TalkAuto => "Automatic", "自动";
    OpenBoxKey => "Type a task: ", "输入任务：";
    SpeechChoose => "Speech to Text…", "语音识别…";
    SpeechTitle => "Speech to text", "语音识别";
    SpeechHint => "A speech model, for example whisper-local:base or openai:gpt-4o-mini-transcribe. Leave empty for the brain's default.", "语音识别模型，例如 whisper-local:base 或 openai:gpt-4o-mini-transcribe。留空则用大脑默认设置。";
    SpeechDefault => "brain default", "大脑默认";
    BadSpeech => "The speech model can not start with \"-\" or contain spaces.", "语音模型不能以“-”开头，也不能包含空格。";
    PermissionsMenu => "Permissions", "权限";
    PermScreen => "Screen Recording", "屏幕录制";
    PermMic => "Microphone", "麦克风";
    PermAccessibility => "Accessibility", "辅助功能";
    PermInput => "Input Monitoring", "输入监控";
    PermScreenWhy => "to see the screen or the shared app", "用来看屏幕或共享的应用";
    PermMicWhy => "to hear you while you hold the talk key", "按住说话键时听你说话";
    PermAccessibilityWhy => "to read the shared app's controls and act in it", "读取共享应用的控件并在里面操作";
    PermInputWhy => "to notice your own typing and Esc twice", "察觉你自己的输入和两次 Esc";
    SetupMenu => "Set Up Permissions…", "设置权限…";
    SetupTitle => "Welcome to Freefall", "欢迎使用 Freefall";
    SetupBody => "For what you picked, Freefall needs these permissions. Turn each on in System Settings, then come back:", "按你现在的设置，Freefall 需要以下权限。请在系统设置里逐个打开，然后回到这里：";
    SetupDone => "Every permission your settings need is on.", "当前设置需要的权限都已打开。";
    OpenSettings => "Open System Settings", "打开系统设置";
    Later => "Later", "稍后";
    NoMic => "No microphone access. Allow Freefall in System Settings > Privacy & Security > Microphone.", "没有麦克风权限。请在“系统设置 > 隐私与安全性 > 麦克风”里允许 Freefall。";
    MicFailed => "The microphone did not start: ", "麦克风无法启动：";
    HotkeyTaken => "Another app uses this shortcut: ", "这个快捷键已被其他应用占用：";
    KeyChoose => "API Key…", "API 密钥…";
    KeySaved => "saved", "已保存";
    KeyNone => "not set", "未设置";
    KeyTitle => "API key", "API 密钥";
    KeyHint => "Saved in the macOS Keychain, never in a file; the Swift app uses the same entry. Leave empty to remove it.", "保存在 macOS 钥匙串里，不会写进文件；和 Swift 版共用同一条。留空即删除。";
    BadKey => "A key is one line with no spaces.", "密钥应为一行，不能有空格。";
    KeyFailed => "The Keychain did not take the key: ", "钥匙串没能保存密钥：";
    SettingsMenu => "Settings…", "设置…";
    SettingsTitle => "Freefall Settings", "Freefall 设置";
    Save => "Save", "保存";
    FieldProvider => "Provider", "服务商";
    FieldShare => "Only this app", "只共享此应用";
    FieldShareHint => "empty: the whole screen", "留空：整个屏幕";
    KeyNotNeeded => "not needed", "不需要";
    ClearKey => "Remove saved key", "删除已存密钥";
}

pub fn t(key: Text, lang: Lang) -> &'static str {
    key.get(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_has_both_languages() {
        for k in Text::ALL {
            let (en, zh) = (k.get(Lang::En), k.get(Lang::ZhHans));
            assert!(!en.is_empty() && !zh.is_empty(), "{k:?}");
            // Words the user reads in Chinese must not be the English text,
            // except names that stay as they are.
            let same_ok = matches!(k, Text::AppName | Text::LanguageEn | Text::LanguageZh);
            assert!(same_ok || en != zh, "{k:?} is not translated");
        }
    }

    #[test]
    fn system_language_and_choice() {
        assert_eq!(Lang::from_locale("zh-Hans-CN"), Lang::ZhHans);
        assert_eq!(Lang::from_locale("zh_TW.UTF-8"), Lang::ZhHans);
        assert_eq!(Lang::from_locale("en_US"), Lang::En);
        assert_eq!(Lang::from_locale(""), Lang::En);
        assert_eq!(LangChoice::System.resolve(Lang::ZhHans), Lang::ZhHans);
        assert_eq!(LangChoice::En.resolve(Lang::ZhHans), Lang::En);
        assert_eq!(Lang::ZhHans.tag(), "zh-Hans");
        assert_eq!(serde_json::to_string(&LangChoice::ZhHans).unwrap(), "\"zh-Hans\"");
        assert_eq!(t(Text::Quit, Lang::ZhHans), "退出 Freefall");
    }
}
