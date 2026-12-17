//! The locked-down `codex app-server` command line (providers/chatgpt.py
//! `launch_argv`): every tool Freefall does not need is turned off, and so is
//! every MCP server in the user's Codex config. A Codex that cannot be locked
//! down is refused (fail closed).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::trust::{Ran, run};
use crate::ProviderError;

/// Codex features turned off for the Freefall process, when this Codex
/// version has them (an unknown `--disable` name makes Codex refuse to start).
pub const DISABLE_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "image_generation",
    "view_image",
    "multi_agent",
    "multi_agent_v2",
    "memories",
    "hooks",
    "goals",
    "sleep_tool",
    "tool_suggest",
    "web_search_request",
    "web_search_cached",
    "standalone_web_search",
    "skill_mcp_dependency_install",
    "request_permissions_tool",
];

/// Refuse to run a Codex that cannot turn these off.
pub const REQUIRED_DISABLED: &[&str] = &["shell_tool"];

pub const MCP_LIST_FAILED: &str = "could not list Codex MCP servers, so Freefall cannot turn them off";

/// How a Codex CLI command is run: `argv` -> what it left, or None.
pub struct Runner<'a> {
    pub env: &'a BTreeMap<String, String>,
    pub home: &'a Path,
}

impl Runner<'_> {
    pub async fn run(&self, argv: &[String]) -> Option<Ran> {
        run(argv, self.env, self.home, Duration::from_secs(15)).await
    }
}

/// Sign-in state from `codex login status`, as a category; the output itself
/// is never returned or printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    ChatGpt,
    ApiKey,
    SignedOut,
    Unknown,
}

impl Login {
    pub fn as_str(self) -> &'static str {
        match self {
            Login::ChatGpt => "chatgpt",
            Login::ApiKey => "api-key",
            Login::SignedOut => "signed-out",
            Login::Unknown => "unknown",
        }
    }

    /// `login_status`'s classification of one finished run.
    pub fn classify(ran: Option<&Ran>) -> Login {
        let Some(r) = ran else {
            return Login::Unknown;
        };
        let text = format!("{}\n{}", r.stdout, r.stderr).to_lowercase();
        if r.code != 0 || text.contains("not logged in") {
            Login::SignedOut
        } else if text.contains("chatgpt") {
            Login::ChatGpt
        } else if text.contains("api key") {
            Login::ApiKey
        } else {
            Login::Unknown
        }
    }
}

pub async fn login_status(codex: &str, runner: &Runner<'_>) -> Login {
    let r = runner.run(&[codex.into(), "login".into(), "status".into()]).await;
    Login::classify(r.as_ref())
}

pub async fn available_features(codex: &str, runner: &Runner<'_>) -> BTreeSet<String> {
    match runner.run(&[codex.into(), "features".into(), "list".into()]).await {
        Some(r) if r.code == 0 => r
            .stdout
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(str::to_string)
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// The names in `codex mcp list --json` output, or None when the list cannot
/// be read completely (an entry we cannot name is a server we cannot turn off).
pub fn mcp_names(stdout: &str) -> Option<Vec<String>> {
    let data: Value = serde_json::from_str(stdout).ok()?;
    data.as_array()?
        .iter()
        .map(|s| {
            s.get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .map(str::to_string)
        })
        .collect()
}

/// Every MCP server name in the user's Codex config. `flags` are the
/// app-server's `--disable` flags: with plugins off, plugin servers are gone,
/// and an override for a server Codex does not have makes it refuse to start.
pub async fn mcp_server_names(codex: &str, runner: &Runner<'_>, flags: &[String]) -> Option<Vec<String>> {
    let mut argv = vec![codex.to_string()];
    argv.extend(flags.iter().cloned());
    argv.extend(["mcp", "list", "--json"].map(String::from));
    match runner.run(&argv).await {
        Some(r) if r.code == 0 => mcp_names(&r.stdout),
        _ => None,
    }
}

fn bare_key(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Python's `repr()` of a name for an error message.
pub(crate) fn repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{}\"", s.replace('\\', "\\\\"))
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// The command line from what this Codex reported.
pub fn build_argv(
    codex: &str,
    features: &BTreeSet<String>,
    names: Option<Vec<String>>,
) -> Result<Vec<String>, ProviderError> {
    let names = names.ok_or_else(|| ProviderError::Failed(MCP_LIST_FAILED.into()))?;
    let mut argv = vec![codex.to_string(), "app-server".into()];
    argv.extend(disable_flags(features));
    argv.extend(["-c".to_string(), "web_search=\"disabled\"".to_string()]);
    // Every server, also those already off: the override is what we can prove.
    for name in names {
        if !bare_key(&name) {
            return Err(ProviderError::Failed(format!(
                "cannot turn off the Codex MCP server {} for Freefall; rename or disable it in ~/.codex/config.toml",
                repr(&name)
            )));
        }
        argv.extend(["-c".to_string(), format!("mcp_servers.{name}.enabled=false")]);
    }
    Ok(argv)
}

fn missing_required(features: &BTreeSet<String>) -> Result<(), ProviderError> {
    let missing: Vec<&str> = REQUIRED_DISABLED
        .iter()
        .copied()
        .filter(|f| !features.contains(*f))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(ProviderError::Failed(format!(
            "this Codex CLI cannot turn off {}, so Freefall will not run it. Update Codex (`codex --version`) and \
             try again.",
            missing.join(", ")
        )))
    }
}

fn disable_flags(features: &BTreeSet<String>) -> Vec<String> {
    DISABLE_FEATURES
        .iter()
        .filter(|f| features.contains(**f))
        .flat_map(|f| ["--disable".to_string(), f.to_string()])
        .collect()
}

/// The locked-down `codex app-server` command line, or why this Codex
/// cannot be locked down.
pub async fn launch_argv(codex: &str, runner: &Runner<'_>) -> Result<Vec<String>, ProviderError> {
    let features = available_features(codex, runner).await;
    missing_required(&features)?;
    let names = mcp_server_names(codex, runner, &disable_flags(&features)).await;
    build_argv(codex, &features, names)
}

/// The MCP server names `launch_argv` turned off.
pub fn disabled_mcp_servers(argv: &[String]) -> BTreeSet<String> {
    argv.iter()
        .filter_map(|a| a.strip_prefix("mcp_servers.")?.strip_suffix(".enabled=false"))
        .map(str::to_string)
        .collect()
}
