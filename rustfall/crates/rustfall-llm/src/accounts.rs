//! Agent CLIs signed in on this computer (accounts.py): each CLI's own
//! status command, all at once, each with its own deadline: `codex login
//! status`, `claude auth status`, `agy login --status`.
//!
//! Same boundary as the ChatGPT plan provider: the CLI is found only in
//! trusted places and run with a trimmed environment (no API keys) and the
//! home folder as working folder. Rustfall never reads, copies or opens
//! another tool's credential files; the output is reduced to a category and
//! dropped (it can hold an email address or a masked key).
//!
//! Only a ChatGPT sign-in can be used as a model today (`chatgpt:`).
//! Anthropic's terms do not let other apps route requests through a Claude
//! plan, so a signed-in Claude Code leads to an Anthropic API key instead.
//! There is no Antigravity route yet.
//!
//! Unlike Python (one pipe for both), stdout and stderr are read apart and
//! classified together.

use std::path::Path;
use std::time::Duration;

use rustfall_config::Env;
use serde_json::Value;

use crate::chatgpt::trust::{self, Ran};

pub const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    SignedIn,
    ApiKeyOnly,
    SignedOut,
    Unknown,
    TimedOut,
    Missing,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::SignedIn => "signed-in",
            State::ApiKeyOnly => "api-key-only",
            State::SignedOut => "signed-out",
            State::Unknown => "unknown",
            State::TimedOut => "timed-out",
            State::Missing => "missing",
        }
    }

    fn words(self) -> String {
        match self {
            State::SignedIn => "signed in".into(),
            State::ApiKeyOnly => "signed in with an API key".into(),
            State::SignedOut => "not signed in".into(),
            State::Unknown => "sign-in state unknown".into(),
            State::TimedOut => format!("no answer within {} s", TIMEOUT.as_secs()),
            State::Missing => "not found".into(),
        }
    }
}

fn classify_codex(code: i32, text: &str) -> State {
    let t = text.to_lowercase();
    if code != 0 || t.contains("not logged in") {
        State::SignedOut
    } else if t.contains("chatgpt") {
        State::SignedIn
    } else if t.contains("api key") {
        State::ApiKeyOnly
    } else {
        State::Unknown
    }
}

fn classify_claude(code: i32, text: &str) -> State {
    if code != 0 {
        return State::SignedOut;
    }
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        return State::Unknown;
    };
    if end < start {
        return State::Unknown;
    }
    let Ok(data) = serde_json::from_str::<Value>(&text[start..=end]) else {
        return State::Unknown;
    };
    match data.get("loggedIn") {
        Some(Value::Bool(true)) => State::SignedIn,
        Some(Value::Bool(false)) => State::SignedOut,
        _ => State::Unknown,
    }
}

fn classify_exit(code: i32, _text: &str) -> State {
    if code == 0 { State::SignedIn } else { State::SignedOut }
}

pub struct AgentCli {
    pub id: &'static str,
    pub binary: &'static str,
    pub args: &'static [&'static str],
    /// What the account is called.
    pub account: &'static str,
    /// What using it means in Freefall.
    pub route: &'static str,
    pub classify: fn(i32, &str) -> State,
}

pub const CLIS: &[AgentCli] = &[
    AgentCli {
        id: "codex",
        binary: "codex",
        args: &["login", "status"],
        account: "ChatGPT",
        route: "provider chatgpt: (no API key)",
        classify: classify_codex,
    },
    AgentCli {
        id: "claude",
        binary: "claude",
        args: &["auth", "status"],
        account: "Claude",
        route: "an Anthropic API key (other apps may not use a Claude plan)",
        classify: classify_claude,
    },
    AgentCli {
        id: "antigravity",
        binary: "agy",
        args: &["login", "--status"],
        account: "Antigravity",
        route: "a Gemini API key (no Antigravity route yet)",
        classify: classify_exit,
    },
];

/// Where a CLI keeps its own settings; never a key.
const CONFIG_VARS: &[&str] = &["CLAUDE_CONFIG_DIR"];

/// The category of one finished status command.
pub fn classify(cli: &AgentCli, ran: &Ran) -> State {
    let text = format!("{}\n{}", ran.stdout, ran.stderr);
    (cli.classify)(ran.code, &text)
}

pub fn find(cli: &AgentCli, codex_bin: &str, env: &dyn Env, home: &Path) -> Option<String> {
    if cli.id == "codex" {
        trust::find_codex(codex_bin, env, home)
    } else {
        trust::find_binary(cli.binary, env, home)
    }
}

/// One CLI's category.
pub async fn check(cli: &AgentCli, codex_bin: &str, env: &dyn Env, home: &Path, timeout: Duration) -> State {
    let Some(exe) = find(cli, codex_bin, env, home) else {
        return State::Missing;
    };
    let mut child = trust::child_env(&exe, env, home);
    for name in CONFIG_VARS {
        if let Some(v) = env.get(name) {
            child.insert(name.to_string(), v);
        }
    }
    let mut argv = vec![exe];
    argv.extend(cli.args.iter().map(|a| a.to_string()));
    match trust::run(&argv, &child, home, timeout).await {
        Some(r) => classify(cli, &r),
        None => State::TimedOut,
    }
}

/// Every CLI at once; returns when all answered or ran out of time.
pub async fn detect(codex_bin: &str, env: &dyn Env, home: &Path, timeout: Duration) -> Vec<(&'static str, State)> {
    let checks = CLIS.iter().map(|c| async move {
        let state = tokio::time::timeout(
            timeout + Duration::from_secs(3),
            check(c, codex_bin, env, home, timeout),
        )
        .await
        .unwrap_or(State::TimedOut);
        (c.id, state)
    });
    futures_util::future::join_all(checks).await
}

/// Plain lines for `doctor`: what is signed in and what Freefall does with it.
pub fn summary(found: &[(&str, State)]) -> Vec<String> {
    CLIS.iter()
        .map(|c| {
            let state = found
                .iter()
                .find(|(id, _)| *id == c.id)
                .map(|(_, s)| *s)
                .unwrap_or(State::Missing);
            let mut line = format!("{} ({}): {}", c.account, c.binary, state.words());
            if state == State::SignedIn {
                line += &format!("; use {}", c.route);
            }
            line
        })
        .collect()
}
