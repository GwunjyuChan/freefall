//! The language of user-facing texts: English or Simplified Chinese.
//!
//! Rustfall writes every message in English, as the Python brain does, and
//! translates at the edge: an error the app shows, a `rustfall` command's
//! output. [`Lang::tr`] looks the English text up in [`CATALOG`]; a text the
//! catalog does not know (a model's words, a provider's error) stays as it is.
//!
//! What is never translated: protocol keys and error codes, and the labels
//! of `computer.label.updated` ("Listening", "Thinking", ...), which clients
//! compare as states and translate themselves for display.
//!
//! Which language: `session.create`'s `ui_language` for a session, else the
//! `ui_language` setting (config or `FREEFALL_UI_LANGUAGE`), else the system
//! locale (`LC_ALL`, `LC_MESSAGES`, `LANG`), else English.

use crate::Env;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    En,
    /// Simplified Chinese.
    Zh,
}

impl Lang {
    /// A language tag or locale ("en", "en-US", "zh", "zh-Hans", "zh_CN.UTF-8",
    /// "中文"). None for "auto", "" and anything else.
    pub fn parse(s: &str) -> Option<Lang> {
        let s = s.trim().to_lowercase();
        let base = s.split(['-', '_', '.', '@']).next().unwrap_or("");
        match base {
            "en" | "english" => Some(Lang::En),
            "zh" | "chinese" | "中文" | "简体中文" => Some(Lang::Zh),
            _ => None,
        }
    }

    /// The tag sent on the wire.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Zh => "zh-Hans",
        }
    }

    /// The first locale variable that is set, if it names a known language.
    pub fn from_locale(env: &dyn Env) -> Option<Lang> {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|k| env.get(k))
            .find(|v| !v.trim().is_empty())
            .and_then(|v| Lang::parse(&v))
    }

    /// `text` in this language: English as written, or its catalog
    /// translation; unknown text unchanged.
    pub fn tr(self, text: &str) -> String {
        match self {
            Lang::En => text.to_string(),
            Lang::Zh => translate(text, 2).unwrap_or_else(|| text.to_string()),
        }
    }

    /// The English text or the Chinese one, for texts written at the call
    /// site (CLI output with values in it).
    pub fn pick(self, en: impl Into<String>, zh: impl Into<String>) -> String {
        match self {
            Lang::En => en.into(),
            Lang::Zh => zh.into(),
        }
    }
}

/// English template -> Simplified Chinese template. `{name}` stands for any
/// non-empty text; a value that is itself a whole catalog text is translated
/// too ("Stopped: the same actions kept repeating"). Exact texts and longer
/// templates come before shorter ones that could also match.
///
/// App names in Settings paths ("Settings > Models") and mode names
/// ("Dry-run", "Background", "Drive", "Guide") stay as the app shows them.
pub const CATALOG: &[(&str, &str)] = &[
    // session and keys
    ("Invalid event or busy session", "事件无效，或会话正忙"),
    (
        "The Demo model is scripted and runs in dry-run only. Switch to Dry-run, or pick a real model for \
         Background or Drive.",
        "Demo 模型是预设脚本，只能在 Dry-run 下运行。请切换到 Dry-run，或为 Background 或 Drive 选择一个真实模型。",
    ),
    (
        "No key for {vendor} speech to text. Add it in Settings > Models, or pick a speech model on this Mac \
         in Settings > Voice. You can still type.",
        "没有 {vendor} 语音转文字的密钥。请在 Settings > Models 中添加，或在 Settings > Voice 中选择本机的语音模型。你仍然可以打字。",
    ),
    (
        "No key for {vendor}. Add it in Settings > Models, or set {env}.",
        "没有 {vendor} 的密钥。请在 Settings > Models 中添加，或设置环境变量 {env}。",
    ),
    // ChatGPT plan (Codex CLI)
    (
        "the Codex CLI is not signed in. Run `codex login` in Terminal and choose Sign in with ChatGPT.",
        "Codex CLI 还没有登录。请在终端里运行 `codex login`，然后选择 Sign in with ChatGPT。",
    ),
    (
        "Freefall could not find a trusted Codex CLI. Install it yourself (see developers.openai.com/codex), run \
         `codex login`, or set codex_bin / FREEFALL_CODEX_BIN to its absolute path.",
        "Freefall 找不到可信的 Codex CLI。请自行安装（见 developers.openai.com/codex），运行 `codex login`，或把 \
         codex_bin / FREEFALL_CODEX_BIN 设为它的绝对路径。",
    ),
    ("the Codex turn took longer than {n} s", "Codex 这一轮用了超过 {n} 秒"),
    (
        "the Codex CLI stopped mid-turn: {why}",
        "Codex CLI 在这一轮中途停止了：{why}",
    ),
    ("the Codex CLI stopped mid-turn", "Codex CLI 在这一轮中途停止了"),
    (
        "Codex started a {kind} step, which Freefall does not allow; the step was stopped",
        "Codex 开始了一个 {kind} 步骤，Freefall 不允许这样做；这一步已停止",
    ),
    // model catalogs
    (
        "could not fetch the {vendor} catalog ({reason}) and there is no cached copy",
        "无法获取 {vendor} 的模型目录（{reason}），也没有缓存的副本",
    ),
    (
        "--vision, --tools, --json and --refresh work with --provider openrouter or vercel only",
        "--vision、--tools、--json 和 --refresh 只能和 --provider openrouter 或 vercel 一起用",
    ),
    // voice
    ("No speech heard", "没听到说话"),
    ("Still transcribing, try again", "还在转写，请再试一次"),
    ("No audio: hold the talk keys", "没有录到声音：请按住说话键"),
    ("Speech recognized. Task did not start.", "已识别语音，但任务没有开始。"),
    ("Heard stop. Could not stop the task.", "听到了“停止”，但没能停止任务。"),
    (
        "That push to talk ran past {n} s, the most Freefall transcribes at a time. Nothing was sent. Say it in \
         shorter parts, or type it.",
        "这次按键说话超过了 {n} 秒，这是 Freefall 一次能转写的上限。什么都没有发送。请分几段说，或者直接打字。",
    ),
    (
        "That was {n} s of speech; {vendor} transcribes at most {limit} s at a time. Nothing was sent. Say it \
         in shorter parts, or type it.",
        "这段话有 {n} 秒；{vendor} 一次最多转写 {limit} 秒。什么都没有发送。请分几段说，或者直接打字。",
    ),
    (
        "The speech model {model} is not downloaded. Download it in Settings > Voice, or run: rustfall \
         speech-model install {spec}",
        "语音模型 {model} 还没有下载。请在 Settings > Voice 中下载，或运行：rustfall speech-model install {spec}",
    ),
    (
        "On-device speech needs ONNX Runtime, which this brain cannot find. Freefall's installer includes it; or \
         set FREEFALL_ONNXRUNTIME to the path of the ONNX Runtime library (1.17 or newer).",
        "本机语音识别需要 ONNX Runtime，但这个大脑找不到它。Freefall 的安装包里自带它；也可以把 FREEFALL_ONNXRUNTIME 设为 ONNX Runtime 库文件的路径（1.17 或更新版本）。",
    ),
    (
        "Cannot load ONNX Runtime ({path}): {why}",
        "无法加载 ONNX Runtime（{path}）：{why}",
    ),
    ("On-device speech failed. Try typing.", "本机语音识别失败。请试试打字。"),
    ("Speech service timed out. Try again.", "语音服务超时。请再试一次。"),
    ("Cannot reach the speech service.", "连不上语音服务。"),
    ("Speech service connection failed.", "语音服务连接失败。"),
    ("Transcription failed. Try typing.", "转写失败。请试试打字。"),
    ("Transcription failed ({reason}).", "转写失败（{reason}）。"),
    // speech-model
    (
        "Cannot create the speech model folder: {why}",
        "无法创建语音模型文件夹：{why}",
    ),
    (
        "Download failed ({name}). Check your connection and try again.",
        "下载失败（{name}）。请检查网络连接后重试。",
    ),
    (
        "The downloaded file {name} is not the expected one. Try again.",
        "下载的文件 {name} 与预期不符。请重试。",
    ),
    ("Cannot save the speech model: {why}", "无法保存语音模型：{why}"),
    ("Cannot remove the speech model: {why}", "无法删除语音模型：{why}"),
    // tasks
    ("Task exceeded its time limit", "任务超出了时间限制"),
    ("Task failed", "任务失败"),
    ("Task failed: {reason}", "任务失败：{reason}"),
    (
        "Stopped after {n} turns without finishing",
        "进行了 {n} 轮仍未完成，已停止",
    ),
    ("the same actions kept repeating", "同样的操作一直在重复"),
    ("Stopped: {reason}", "已停止：{reason}"),
    ("Task stopped", "任务已停止"),
    ("Task stopped: {reason}", "任务已停止：{reason}"),
    ("Task ended without verification", "任务已结束，但没有确认是否完成"),
    (
        "Task ended without verification: {reason}",
        "任务已结束，但没有确认是否完成：{reason}",
    ),
    ("waiting for a fresh frame", "在等新的屏幕画面"),
    ("capture stopped", "屏幕捕获已停止"),
    // instant commands
    ("“{title}” did not run: {why}", "“{title}”没有执行：{why}"),
    (
        "only HTTP, HTTPS and mailto drafts are supported",
        "只支持 HTTP、HTTPS 链接和 mailto 邮件草稿",
    ),
    ("check the link or mail address", "请检查链接或邮件地址"),
    ("no app or folder by that name", "没有这个名字的应用或文件夹"),
    (
        "this session only acts in its target app",
        "这个会话只在它的目标应用里操作",
    ),
    ("the screen changed; try again", "屏幕变了，请再试一次"),
    ("that mode is not available", "这个模式不可用"),
    (
        "Guide mode never acts; switch to Background or Drive to run it",
        "Guide 模式从不动手操作；要执行，请切换到 Background 或 Drive",
    ),
    ("blocked by the safety gate", "被安全检查拦下了"),
    ("stopped", "已停止"),
    (
        "No screen frame yet: Freefall needs Screen Recording to act.",
        "还没有屏幕画面：Freefall 需要“屏幕录制”权限才能操作。",
    ),
    ("no screen frame yet", "还没有屏幕画面"),
    (
        "open_scheme_refused: use an HTTP or HTTPS link or a mailto draft",
        "open_scheme_refused：请使用 HTTP 或 HTTPS 链接，或 mailto 邮件草稿",
    ),
    (
        "open_invalid_url: check the address and encode spaces as %20",
        "open_invalid_url：请检查地址，空格要写成 %20",
    ),
    ("open address exceeds {n} characters", "要打开的地址超过了 {n} 个字符"),
    (
        "Point at what to click, then hold the talk keys and say “click”: the pointer is not over the screen \
         Freefall sees.",
        "先把鼠标指向要点击的东西，再按住说话键说“点击”：现在鼠标不在 Freefall 看到的屏幕上。",
    ),
    // per-app notes
    ("app name is empty", "应用名是空的"),
    (
        "app name must be printable and at most {n} characters",
        "应用名只能是可显示的文字，最多 {n} 个字符",
    ),
    ("note is empty", "备注是空的"),
    ("a note is one line of plain text", "一条备注只能是一行纯文字"),
    ("a note is at most {n} characters", "一条备注最多 {n} 个字符"),
    (
        "notes are kept for at most {n} apps; remove one first",
        "最多为 {n} 个应用保存备注；请先删掉一个",
    ),
    ("{app} already has that note", "{app} 已经有这条备注了"),
    (
        "{app} already has {n} notes; remove some first",
        "{app} 已经有 {n} 条备注了；请先删掉一些",
    ),
    (
        "another program kept the per-app notes locked; try again",
        "另一个程序一直锁着应用备注；请再试一次",
    ),
    // live mode
    (
        "Voice stays on this Mac is on: Live mode would stream your voice to its model",
        "“语音留在这台 Mac 上”已打开：Live 模式会把你的声音传给它的模型",
    ),
    (
        "no {vendor} API key (set {env})",
        "没有 {vendor} 的 API key（请设置 {env}）",
    ),
    (
        "Live cannot use a {scheme}:// proxy; set an http:// or socks5:// proxy",
        "Live 不能使用 {scheme}:// 代理，请设置 http:// 或 socks5:// 代理",
    ),
    ("live session closed", "Live 会话已关闭"),
    // insert and notices
    (
        "Private mode inserts only into the shared app; switch to it first",
        "私密模式只会插入到共享的应用里；请先切换到那个应用",
    ),
    ("Insert did not run", "插入没有执行"),
    (
        "I copied a picture to your clipboard. It replaced what you had copied before.",
        "我把一张图片复制到了你的剪贴板，替换了你之前复制的内容。",
    ),
];

enum Seg<'a> {
    Lit(&'a str),
    Var(&'a str),
}

fn segments(t: &str) -> Vec<Seg<'_>> {
    let mut out = Vec::new();
    let mut rest = t;
    while let Some(open) = rest.find('{') {
        let Some(len) = rest[open..].find('}') else { break };
        if open > 0 {
            out.push(Seg::Lit(&rest[..open]));
        }
        out.push(Seg::Var(&rest[open + 1..open + len]));
        rest = &rest[open + len + 1..];
    }
    if !rest.is_empty() {
        out.push(Seg::Lit(rest));
    }
    out
}

/// Bind `segs` to all of `text`, leftmost-shortest values first.
fn bind<'t>(segs: &[Seg<'_>], text: &'t str, vars: &mut Vec<&'t str>) -> bool {
    match segs.split_first() {
        None => text.is_empty(),
        Some((Seg::Lit(l), rest)) => text.strip_prefix(l).is_some_and(|t| bind(rest, t, vars)),
        Some((Seg::Var(_), rest)) => {
            let ends = text.char_indices().map(|(i, _)| i).skip(1).chain([text.len()]);
            for end in ends {
                vars.push(&text[..end]);
                if bind(rest, &text[end..], vars) {
                    return true;
                }
                vars.pop();
            }
            false
        }
    }
}

fn translate(text: &str, depth: u8) -> Option<String> {
    for (en, zh) in CATALOG {
        let segs = segments(en);
        let mut vals = Vec::new();
        if !bind(&segs, text, &mut vals) {
            continue;
        }
        let names: Vec<&str> = segs
            .iter()
            .filter_map(|s| match s {
                Seg::Var(n) => Some(*n),
                Seg::Lit(_) => None,
            })
            .collect();
        let mut out = String::new();
        for seg in segments(zh) {
            match seg {
                Seg::Lit(l) => out.push_str(l),
                Seg::Var(n) => {
                    let val = names.iter().position(|m| *m == n).map_or("", |i| vals[i]);
                    match (depth > 0).then(|| translate(val, depth - 1)).flatten() {
                        Some(t) => out.push_str(&t),
                        None => out.push_str(val),
                    }
                }
            }
        }
        return Some(out);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn vars(t: &str) -> BTreeSet<&str> {
        segments(t)
            .into_iter()
            .filter_map(|s| match s {
                Seg::Var(n) => Some(n),
                Seg::Lit(_) => None,
            })
            .collect()
    }

    #[test]
    fn every_translation_keeps_its_values() {
        let mut seen = BTreeSet::new();
        for (en, zh) in CATALOG {
            assert!(seen.insert(*en), "listed twice: {en}");
            assert_eq!(vars(en), vars(zh), "{en}");
            assert!(!zh.is_empty() && zh != en, "{en}");
        }
    }

    #[test]
    fn every_entry_translates_itself() {
        // No earlier template swallows a later text.
        for (en, zh) in CATALOG {
            if vars(en).is_empty() {
                assert_eq!(Lang::Zh.tr(en), *zh, "{en}");
            }
        }
    }

    #[test]
    fn templates_fill_and_nest() {
        let zh = Lang::Zh;
        assert_eq!(zh.tr("No speech heard"), "没听到说话");
        assert_eq!(
            zh.tr("No key for OpenAI. Add it in Settings > Models, or set OPENAI_API_KEY."),
            "没有 OpenAI 的密钥。请在 Settings > Models 中添加，或设置环境变量 OPENAI_API_KEY。"
        );
        assert_eq!(
            zh.tr("Stopped: the same actions kept repeating"),
            "已停止：同样的操作一直在重复"
        );
        assert_eq!(
            zh.tr("“open Safari” did not run: no app or folder by that name"),
            "“open Safari”没有执行：没有这个名字的应用或文件夹"
        );
        assert_eq!(zh.tr("Task failed: HTTP 500"), "任务失败：HTTP 500");
        assert_eq!(
            zh.tr("Stopped after 6 turns without finishing"),
            "进行了 6 轮仍未完成，已停止"
        );
        // Unknown text (a model's or provider's words) passes through.
        assert_eq!(zh.tr("I opened the page."), "I opened the page.");
        assert_eq!(Lang::En.tr("No speech heard"), "No speech heard");
    }

    #[test]
    fn languages_parse_from_tags_and_locales() {
        for s in ["zh", "zh-Hans", "zh_CN.UTF-8", "ZH-cn", "中文", "chinese"] {
            assert_eq!(Lang::parse(s), Some(Lang::Zh), "{s}");
        }
        for s in ["en", "en-US", "en_GB.UTF-8", "English"] {
            assert_eq!(Lang::parse(s), Some(Lang::En), "{s}");
        }
        for s in ["", "auto", "C", "POSIX", "fr_FR.UTF-8"] {
            assert_eq!(Lang::parse(s), None, "{s}");
        }
        struct E(&'static [(&'static str, &'static str)]);
        impl Env for E {
            fn get(&self, name: &str) -> Option<String> {
                self.0.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_string())
            }
        }
        assert_eq!(Lang::from_locale(&E(&[("LANG", "zh_CN.UTF-8")])), Some(Lang::Zh));
        assert_eq!(
            Lang::from_locale(&E(&[("LC_ALL", "en_US.UTF-8"), ("LANG", "zh_CN.UTF-8")])),
            Some(Lang::En)
        );
        assert_eq!(
            Lang::from_locale(&E(&[("LC_ALL", ""), ("LANG", "zh_TW")])),
            Some(Lang::Zh)
        );
        assert_eq!(Lang::from_locale(&E(&[])), None);
    }
}
