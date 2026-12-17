//! ChatGPT plan provider: plans through the user's own Codex CLI
//! (providers/chatgpt.py).
//!
//! `chatgpt:` runs the Codex CLI the user already installed and signed in
//! with (`codex login`), in app-server mode over stdio (JSON-RPC, one JSON
//! object per line). People with a ChatGPT plan can then use Freefall
//! without an API key.
//!
//! - The CLI is found only in trusted places ([`trust`]) and run with a
//!   trimmed environment (no API keys), never installed or downloaded.
//! - The user's Codex credentials are never read, copied or forwarded:
//!   sign-in state comes from `account/read` (account type and plan) or
//!   `codex login status`, whose output is classified and never printed.
//! - Codex runs locked down ([`launch`]): the shell, apps, plugins, browser,
//!   computer use, image tools, sub-agents and web search are off, every
//!   configured MCP server is disabled (and the running app-server must then
//!   report none on), the sandbox is read-only, approvals are never granted,
//!   threads are ephemeral and the working folder is an empty one. The model
//!   gets exactly one tool, `freefall_commands`, which hands command lines
//!   back; they are yielded as plain text, so they go through the same line
//!   parser, safety gate and mode as every other provider. Any other tool
//!   stops the step (fail closed).
//!
//! Each stream is one ephemeral thread with one turn: the brain sends a
//! fresh prompt and context every turn. One app-server is shared per
//! command line.

pub mod client;
pub mod launch;
pub mod trust;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use rustfall_config::{Config, Env, WireFormat};
use serde_json::{Value, json};

use crate::{CoordinateSpace, EventStream, Message, Provider, ProviderError, Request, Role, StreamEvent};
use client::{CodexClient, shared_client};
use launch::Runner;

pub const TOOL_NAME: &str = "freefall_commands";
pub const MAX_LINES_PER_CALL: usize = 24;
pub const MAX_LINE_CHARS: usize = 2000;

pub const TOOL_DESCRIPTION: &str = "Hand Freefall the next command lines to run on the user's Mac. Each string is \
     one command in the Freefall grammar from your instructions (for example: press cmd+t, click 412 230, type \
     \"hello\", done \"summary\"). Freefall checks every line with its safety gate before anything happens.";

pub const SIGN_IN_HINT: &str = "Run `codex login` in Terminal and choose Sign in with ChatGPT.";
pub const INSTALL_HINT: &str = "Freefall could not find a trusted Codex CLI. Install it yourself (see \
     developers.openai.com/codex), run `codex login`, or set codex_bin / FREEFALL_CODEX_BIN to its absolute path.";

/// Thread items a Freefall turn may contain. Anything else means Codex used
/// a tool it should not have: the turn is interrupted and the step fails.
const ALLOWED_ITEMS: &[&str] = &[
    "userMessage",
    "agentMessage",
    "reasoning",
    "plan",
    "dynamicToolCall",
    "contextCompaction",
];
const V1_APPROVALS: &[&str] = &["execCommandApproval", "applyPatchApproval"];
const V2_APPROVALS: &[&str] = &[
    "item/commandExecution/requestApproval",
    "item/fileChange/requestApproval",
];

pub fn tool_spec() -> Value {
    json!({
        "type": "function",
        "name": TOOL_NAME,
        "description": TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "lines": {
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 1,
                    "maxItems": MAX_LINES_PER_CALL,
                    "description": "Command lines, in order, one command per string.",
                }
            },
            "required": ["lines"],
            "additionalProperties": false,
        },
    })
}

pub fn tool_preamble() -> String {
    format!(
        "You are running inside Freefall through the Codex CLI. You have exactly one tool, {TOOL_NAME}. Deliver \
         this turn's command lines by calling {TOOL_NAME} once with all of them, then end your turn. Do not write \
         the commands as chat text and do not use any other tool.\n\n"
    )
}

/// An OS error's words without the "(os error N)" suffix.
pub(crate) fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// Python truthiness of a JSON value.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Tool arguments -> clean command lines (strings only, no blank lines, capped).
pub fn split_lines(raw: &Value) -> Vec<String> {
    let items = match raw {
        Value::Object(o) => o.get("lines").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    let items = match items {
        Value::String(s) => vec![Value::String(s)],
        Value::Array(a) => a,
        _ => return vec![],
    };
    let mut out = Vec::new();
    for item in items.iter().take(MAX_LINES_PER_CALL) {
        let Value::String(item) = item else { continue };
        for line in item.replace('\r', "\n").split('\n') {
            let line = line.trim_matches(py_space);
            if !line.is_empty() {
                out.push(line.chars().take(MAX_LINE_CHARS).collect());
            }
        }
    }
    out.truncate(MAX_LINES_PER_CALL);
    out
}

/// Python's `str.strip()` set.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// (instructions, turn input). Images go inline as data URLs, never to disk.
pub fn build_input(messages: &[Message], images: &[crate::Frame]) -> (String, Vec<Value>) {
    let system = messages
        .iter()
        .filter(|m| m.role == Role::System && !m.content.is_empty())
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let convo: Vec<&Message> = messages
        .iter()
        .filter(|m| m.role != Role::System && !m.content.is_empty())
        .collect();
    let text = if convo.len() == 1 {
        convo[0].content.clone()
    } else {
        convo
            .iter()
            .map(|m| format!("[{}]\n{}", m.role.as_str(), m.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let mut items: Vec<Value> = images
        .iter()
        .map(|f| json!({"type": "image", "url": f.data_url()}))
        .collect();
    let text = if text.is_empty() {
        "Look at the screen and choose the next commands.".to_string()
    } else {
        text
    };
    items.push(json!({"type": "text", "text": text, "text_elements": []}));
    (tool_preamble() + &system, items)
}

/// Plans with the user's ChatGPT plan through their own Codex CLI.
pub struct ChatGptProvider {
    inner: Arc<Inner>,
}

struct Inner {
    name: String,
    model: String,
    codex: Option<String>,
    workdir: Option<PathBuf>,
    effort: String,
    env: BTreeMap<String, String>,
    home: PathBuf,
    argv: tokio::sync::OnceCell<Vec<String>>,
    turn_timeout: Duration,
}

impl ChatGptProvider {
    /// `chatgpt:<model>` ("" or "default" = Codex's default model).
    pub fn new(model: &str, cfg: &Config, env: &dyn Env) -> Self {
        ChatGptProvider {
            inner: Arc::new(Inner::new(model, cfg, env, Duration::from_secs(90))),
        }
    }

    /// Tests: a shorter turn deadline.
    pub fn with_turn_timeout(model: &str, cfg: &Config, env: &dyn Env, t: Duration) -> Self {
        ChatGptProvider {
            inner: Arc::new(Inner::new(model, cfg, env, t)),
        }
    }

    /// The Codex CLI this provider runs, if one was found.
    pub fn codex(&self) -> Option<&str> {
        self.inner.codex.as_deref()
    }
}

impl Inner {
    fn new(model: &str, cfg: &Config, env: &dyn Env, turn_timeout: Duration) -> Self {
        let model = if model == "default" { "" } else { model };
        let home = trust::home(env);
        let codex = trust::find_codex(&cfg.codex_bin, env, &home);
        let env_for = codex
            .as_deref()
            .map(|c| trust::child_env(c, env, &home))
            .unwrap_or_default();
        Inner {
            name: format!("chatgpt:{}", if model.is_empty() { "default" } else { model }),
            model: model.to_string(),
            codex,
            workdir: Some(cfg.data_path(env).join("chatgpt-workdir")),
            effort: cfg.codex_effort.clone(),
            env: env_for,
            home,
            argv: tokio::sync::OnceCell::new(),
            turn_timeout,
        }
    }

    async fn launch(&self) -> Result<&Vec<String>, ProviderError> {
        let Some(codex) = self.codex.as_deref() else {
            return Err(ProviderError::Failed(
                trust::ownership_issue().unwrap_or(INSTALL_HINT).to_string(),
            ));
        };
        self.argv
            .get_or_try_init(|| async {
                let runner = Runner {
                    env: &self.env,
                    home: &self.home,
                };
                launch::launch_argv(codex, &runner).await
            })
            .await
    }

    async fn client(&self) -> Result<Arc<CodexClient>, ProviderError> {
        let argv = self.launch().await?;
        if let Some(d) = &self.workdir {
            make_private_dir(d);
        }
        let client = shared_client(argv, self.workdir.as_deref(), &self.env).await?;
        if client.account.lock().unwrap().is_none() {
            return Err(ProviderError::Failed(format!(
                "the Codex CLI is not signed in. {SIGN_IN_HINT}"
            )));
        }
        Ok(client)
    }

    fn thread_params(&self, instructions: &str) -> Value {
        let mut p = json!({
            "baseInstructions": instructions,
            "sandbox": "read-only",
            "approvalPolicy": "never",
            "ephemeral": true,
            "dynamicTools": [tool_spec()],
            "config": {"web_search": "disabled"},
            "serviceName": "freefall",
        });
        if let Some(d) = &self.workdir {
            p["cwd"] = json!(d.to_string_lossy());
        }
        if !self.model.is_empty() {
            p["model"] = json!(self.model);
        }
        p
    }
}

fn make_private_dir(d: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d);
    }
    #[cfg(not(unix))]
    let _ = std::fs::create_dir_all(d);
}

/// Stops Codex's turn when the stream ends before the turn did (Esc, a new
/// utterance, an error). Fire and forget, so a cancel is never held up.
struct TurnGuard {
    client: Arc<CodexClient>,
    thread_id: String,
    turn_id: String,
    finished: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.client.unsubscribe(&self.thread_id);
        if self.turn_id.is_empty() || self.finished || self.client.is_closed() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (client, params) = (
            self.client.clone(),
            json!({"threadId": self.thread_id, "turnId": self.turn_id}),
        );
        rt.spawn(async move {
            let _ = client.request("turn/interrupt", params, Duration::from_secs(5)).await;
        });
    }
}

async fn deny(client: &CodexClient, msg: &Value) {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let body = if V2_APPROVALS.contains(&method) {
        Ok(json!({"decision": "cancel"}))
    } else if V1_APPROVALS.contains(&method) {
        Ok(json!({"decision": "abort"}))
    } else {
        Err(json!({"code": -32601, "message": "not supported by Freefall"}))
    };
    client.reply(msg, body).await;
}

fn id_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn err_message(v: Option<&Value>) -> String {
    let m = v.and_then(|e| e.get("message")).filter(|m| truthy(m));
    let s = match m {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "unknown".into(),
    };
    s.chars().take(200).collect()
}

impl Provider for ChatGptProvider {
    fn name(&self) -> &str {
        &self.inner.name
    }
    fn format(&self) -> Option<WireFormat> {
        None
    }
    fn base_url(&self) -> &str {
        ""
    }
    fn supports_images(&self) -> bool {
        true
    }
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }

    /// Start the shared app-server now (no thread, no turn, nothing about
    /// the screen), so the first request does not wait for it.
    fn warm(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move { self.inner.client().await.map(|_| ()) })
    }

    fn stream(&self, req: Request) -> EventStream {
        let model = self.inner.clone();
        Box::pin(async_stream::try_stream! {
            let client = model.client().await?;
            let (instructions, items) = build_input(&req.messages, &req.images);
            let started = client
                .request("thread/start", model.thread_params(&instructions), Duration::from_secs(60))
                .await?;
            let thread_id = started.pointer("/thread/id").map(id_str).unwrap_or_default();
            if thread_id.is_empty() {
                Err(ProviderError::Failed("Codex thread/start returned no thread id".into()))?;
            }
            let mut queue = client.subscribe(&thread_id);
            let mut guard = TurnGuard { client: client.clone(), thread_id: thread_id.clone(), turn_id: String::new(), finished: false };
            let mut turn_params = json!({"threadId": thread_id, "input": items});
            if !model.effort.is_empty() {
                turn_params["effort"] = json!(model.effort);
            }
            let turn = client.request("turn/start", turn_params, Duration::from_secs(60)).await?;
            guard.turn_id = turn.pointer("/turn/id").map(id_str).unwrap_or_default();
            yield StreamEvent::Headers;
            let deadline = Instant::now() + model.turn_timeout;
            let mut sent_lines = 0usize;
            let mut text = String::new();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let got = if left.is_zero() { None } else { tokio::time::timeout(left, queue.recv()).await.ok() };
                let Some(msg) = got else {
                    Err(ProviderError::Failed(format!(
                        "the Codex turn took longer than {:.0} s",
                        model.turn_timeout.as_secs_f64()
                    )))?;
                    unreachable!();
                };
                let Some(Some(msg)) = msg else {
                    let tail = client.stderr_tail();
                    Err(ProviderError::Failed(if tail.is_empty() {
                        "the Codex CLI stopped mid-turn".to_string()
                    } else {
                        format!("the Codex CLI stopped mid-turn: {tail}")
                    }))?;
                    unreachable!();
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
                let empty = Value::Object(Default::default());
                let params = msg.get("params").filter(|p| p.is_object()).unwrap_or(&empty).clone();
                if msg.get("id").is_some() {
                    // A request from Codex.
                    let namespace = params.get("namespace").is_some_and(truthy);
                    if method == "item/tool/call" && params.get("tool").and_then(Value::as_str) == Some(TOOL_NAME) && !namespace {
                        let lines = split_lines(params.get("arguments").unwrap_or(&Value::Null));
                        let answer = format!(
                            "Freefall received {} line(s). Each one goes through its safety gate; you will see the \
                             result in the next screenshot. End your turn now.",
                            lines.len()
                        );
                        client
                            .reply(&msg, Ok(json!({"success": true, "contentItems": [{"type": "inputText", "text": answer}]})))
                            .await;
                        for line in lines {
                            sent_lines += 1;
                            yield StreamEvent::Text(line + "\n");
                        }
                        continue;
                    }
                    deny(&client, &msg).await;
                    let what = if method.is_empty() { "a tool".to_string() } else { method.clone() };
                    Err(ProviderError::Failed(format!(
                        "Codex asked for {what}, which Freefall does not allow; the step was stopped"
                    )))?;
                }
                match method.as_str() {
                    "item/started" => {
                        let item = params.get("item").cloned().unwrap_or(Value::Null);
                        let kind = item.get("type").and_then(Value::as_str);
                        let tool = item.get("tool").and_then(Value::as_str);
                        if !kind.is_some_and(|k| ALLOWED_ITEMS.contains(&k)) || (kind == Some("dynamicToolCall") && tool != Some(TOOL_NAME)) {
                            let shown = match item.get("type") {
                                Some(Value::String(s)) => s.clone(),
                                None | Some(Value::Null) => "None".into(),
                                Some(v) => v.to_string(),
                            };
                            Err(ProviderError::Failed(format!(
                                "Codex started a {shown} step, which Freefall does not allow; the step was stopped"
                            )))?;
                        }
                    }
                    "item/agentMessage/delta" => {
                        match params.get("delta") {
                            Some(Value::String(s)) => text.push_str(s),
                            Some(v) if truthy(v) => text.push_str(&v.to_string()),
                            _ => {}
                        }
                    }
                    "thread/tokenUsage/updated" => {
                        let last = params.pointer("/tokenUsage/last");
                        let n = |k: &str| last.and_then(|l| l.get(k)).and_then(Value::as_u64);
                        yield StreamEvent::Usage { input: n("inputTokens"), output: n("outputTokens") };
                    }
                    "error" if !params.get("willRetry").is_some_and(truthy) => {
                        Err(ProviderError::Failed(format!("Codex error: {}", err_message(params.get("error")))))?;
                    }
                    "turn/completed" => {
                        guard.finished = true;
                        let t = params.get("turn").cloned().unwrap_or(Value::Null);
                        if t.get("status").and_then(Value::as_str) == Some("failed") {
                            Err(ProviderError::Failed(format!("Codex turn failed: {}", err_message(t.get("error")))))?;
                        }
                        break;
                    }
                    _ => {}
                }
            }
            let text = text.trim_matches(py_space);
            if sent_lines == 0 && !text.is_empty() {
                // The model wrote its lines as chat text: the parser and the
                // safety gate decide what they are, as for any text provider.
                yield StreamEvent::Text(format!("{text}\n"));
            }
            drop(guard);
        })
    }
}

/// (status line, fix or None) for `doctor`'s "ChatGPT plan" (cli.py
/// `chatgpt_plan_check`). Runs only `codex login status` and reports its
/// category: never a token, never the CLI's own output.
pub async fn plan_check(cfg: &Config, env: &dyn Env) -> (String, Option<String>) {
    let home = trust::home(env);
    let selected = matches!(
        rustfall_config::split_spec(&cfg.provider).0.as_str(),
        "chatgpt" | "codex"
    );
    let Some(codex) = trust::find_codex(&cfg.codex_bin, env, &home) else {
        if trust::ownership_issue().is_some() {
            let line = "Codex CLI lookup skipped (file ownership checks unavailable on this platform)".to_string();
            let fix = "Freefall cannot verify Codex CLI file ownership. Choose another provider.".to_string();
            return (line, selected.then_some(fix));
        }
        return (
            "Codex CLI not found (optional: lets Freefall use your ChatGPT plan, provider chatgpt:)".into(),
            selected.then(|| INSTALL_HINT.to_string()),
        );
    };
    let child = trust::child_env(&codex, env, &home);
    let state = launch::login_status(
        &codex,
        &Runner {
            env: &child,
            home: &home,
        },
    )
    .await;
    let words = match state {
        launch::Login::ChatGpt => "signed in with ChatGPT",
        launch::Login::ApiKey => "signed in with an API key (not a ChatGPT plan)",
        launch::Login::SignedOut => "not signed in",
        launch::Login::Unknown => "sign-in state unknown",
    };
    let tail = if selected {
        "; selected"
    } else {
        "; use it with --provider chatgpt:"
    };
    let line = format!("Codex CLI at {codex}, {words}{tail}");
    let fix = (selected && matches!(state, launch::Login::SignedOut | launch::Login::Unknown))
        .then(|| format!("The ChatGPT plan is selected but the Codex CLI is {words}. {SIGN_IN_HINT}"));
    (line, fix)
}
