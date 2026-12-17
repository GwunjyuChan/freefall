//! JSON-RPC client for `codex app-server` over stdio, one JSON object per
//! line (providers/chatgpt.py `CodexClient`, `ProcessTransport`,
//! `shared_client`). Server requests and notifications are routed to the
//! thread they belong to; a server request for no thread we run is refused.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot};

use super::launch::repr;
use crate::ProviderError;

/// A line longer than this is skipped rather than parsed.
const MAX_LINE: usize = 32 * 1024 * 1024;

fn failed(msg: impl Into<String>) -> ProviderError {
    ProviderError::Failed(msg.into())
}

/// Python's `str(x)[:n]` for an error message from Codex.
fn message(err: Option<&Value>, default: &str) -> String {
    let m = match err.and_then(|e| e.get("message")) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Null) | None => default.to_string(),
        Some(Value::String(_)) => default.to_string(),
        Some(v) => v.to_string(),
    };
    m.chars().take(200).collect()
}

type Pending = HashMap<u64, oneshot::Sender<Result<Value, String>>>;
/// A thread's messages; None when the CLI is gone.
pub type ThreadRx = mpsc::UnboundedReceiver<Option<Value>>;

pub struct CodexClient {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pending: Mutex<Pending>,
    threads: Mutex<HashMap<String, mpsc::UnboundedSender<Option<Value>>>>,
    next: AtomicU64,
    closed: AtomicBool,
    errs: Mutex<VecDeque<String>>,
    /// `account/read`'s account (type and plan, never a token), or None.
    pub account: Mutex<Option<Value>>,
}

/// Marks the client closed when the reader ends, also when its runtime
/// shuts down and drops the reader mid-read. Weak, so a client nobody holds
/// is dropped, and its process killed.
struct ReaderGone(std::sync::Weak<CodexClient>);

impl Drop for ReaderGone {
    fn drop(&mut self) {
        let Some(c) = self.0.upgrade() else {
            return;
        };
        c.closed.store(true, Ordering::SeqCst);
        let tail = c.stderr_tail();
        let gone = if tail.is_empty() {
            "the Codex CLI stopped".to_string()
        } else {
            format!("the Codex CLI stopped: {tail}")
        };
        for (_, tx) in c.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(gone.clone()));
        }
        for tx in c.threads.lock().unwrap().values() {
            let _ = tx.send(None);
        }
    }
}

impl CodexClient {
    /// Start `argv` with `env` as its whole environment and run the reader.
    /// The process is killed when the client is dropped.
    pub fn spawn(
        argv: &[String],
        cwd: Option<&Path>,
        env: &BTreeMap<String, String>,
    ) -> Result<Arc<Self>, ProviderError> {
        let (exe, args) = argv.split_first().ok_or_else(|| failed("no Codex command"))?;
        let mut cmd = tokio::process::Command::new(exe);
        cmd.args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        let mut child = cmd.spawn().map_err(|e| {
            failed(format!(
                "could not start the Codex CLI ({})",
                crate::chatgpt::strerror(&e)
            ))
        })?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failed("the Codex CLI has no output"))?;
        let stderr = child.stderr.take();
        let client = Arc::new(CodexClient {
            stdin: tokio::sync::Mutex::new(stdin),
            child: Mutex::new(Some(child)),
            pending: Mutex::default(),
            threads: Mutex::default(),
            next: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            errs: Mutex::default(),
            account: Mutex::new(None),
        });
        if let Some(stderr) = stderr {
            let weak = Arc::downgrade(&client);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Some(c) = weak.upgrade() else { break };
                    let mut errs = c.errs.lock().unwrap();
                    if errs.len() == 20 {
                        errs.pop_front();
                    }
                    errs.push_back(line.trim_end().to_string());
                }
            });
        }
        let reader = Arc::downgrade(&client);
        tokio::spawn(async move {
            let guard = ReaderGone(reader);
            let mut out = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match out.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if buf.len() > MAX_LINE {
                    continue; // an oversized line: skip it rather than stall
                }
                let Ok(Value::Object(msg)) = serde_json::from_slice::<Value>(&buf) else {
                    continue;
                };
                let Some(c) = guard.0.upgrade() else { break };
                c.route(Value::Object(msg)).await;
            }
            drop(guard);
        });
        Ok(client)
    }

    async fn route(&self, msg: Value) {
        if msg.get("method").is_some() {
            let tid = msg
                .get("params")
                .and_then(|p| p.get("threadId"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty());
            let tx = tid.and_then(|t| self.threads.lock().unwrap().get(t).cloned());
            if let Some(tx) = tx {
                let _ = tx.send(Some(msg));
            } else if msg.get("id").is_some() {
                // A server request for no thread we run: refuse it.
                self.reply(
                    &msg,
                    Err(json!({"code": -32601, "message": "not supported by Freefall"})),
                )
                .await;
            }
        } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            let tx = self.pending.lock().unwrap().remove(&id);
            if let Some(tx) = tx {
                let _ = tx.send(Ok(msg));
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn stderr_tail(&self) -> String {
        let errs = self.errs.lock().unwrap();
        let joined = errs
            .iter()
            .skip(errs.len().saturating_sub(3))
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ");
        let n = joined.chars().count();
        joined.chars().skip(n.saturating_sub(400)).collect()
    }

    async fn send(&self, msg: &Value) -> Result<(), ProviderError> {
        let mut stdin = self.stdin.lock().await;
        let Some(w) = stdin.as_mut() else {
            return Err(failed("the Codex CLI is not running"));
        };
        let mut line = serde_json::to_vec(msg).unwrap_or_default();
        line.push(b'\n');
        let r = async {
            w.write_all(&line).await?;
            w.flush().await
        }
        .await;
        r.map_err(|_| failed("the Codex CLI closed its input"))
    }

    pub async fn notify(&self, method: &str) -> Result<(), ProviderError> {
        self.send(&json!({"method": method})).await
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, ProviderError> {
        if self.is_closed() {
            return Err(failed("the Codex CLI is not running"));
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self.send(&json!({"method": method, "id": id, "params": params})).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        let msg = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(msg))) => msg,
            Ok(Ok(Err(gone))) => return Err(failed(gone)),
            Ok(Err(_)) => return Err(failed("the Codex CLI stopped")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                return Err(failed(format!(
                    "the Codex CLI did not answer {method} in {:.0} s",
                    timeout.as_secs_f64()
                )));
            }
        };
        if let Some(err) = msg.get("error") {
            return Err(failed(format!(
                "Codex {method} failed: {}",
                message(Some(err), "error")
            )));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Answer a request from Codex with a result or an error.
    pub async fn reply(&self, request: &Value, body: Result<Value, Value>) {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let msg = match body {
            Ok(result) => json!({"id": id, "result": result}),
            Err(error) => json!({"id": id, "error": error}),
        };
        let _ = self.send(&msg).await;
    }

    pub fn subscribe(&self, thread_id: &str) -> ThreadRx {
        let (tx, rx) = mpsc::unbounded_channel();
        if self.is_closed() {
            let _ = tx.send(None);
        }
        self.threads.lock().unwrap().insert(thread_id.to_string(), tx);
        rx
    }

    pub fn unsubscribe(&self, thread_id: &str) {
        self.threads.lock().unwrap().remove(thread_id);
    }

    /// initialize, initialized, account/read.
    async fn start(&self) -> Result<(), ProviderError> {
        let info = json!({
            "clientInfo": {"name": "freefall", "title": "Freefall", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true},
        });
        self.request("initialize", info, Duration::from_secs(30)).await?;
        self.notify("initialized").await?;
        let acct = self.request("account/read", json!({}), Duration::from_secs(30)).await?;
        *self.account.lock().unwrap() = acct.get("account").filter(|a| !a.is_null()).cloned();
        Ok(())
    }

    /// Close stdin, give the CLI 2 s to exit, then kill it.
    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stdin.lock().await.take();
        let child = self.child.lock().unwrap().take();
        if let Some(mut child) = child
            && tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

/// Ask the running app-server which MCP servers it has. Every one must be a
/// server Freefall turned off, with no tools. Anything else, or no answer,
/// stops the provider before any thread starts (fail closed).
pub async fn verify_no_mcp(client: &CodexClient, disabled: &BTreeSet<String>) -> Result<(), ProviderError> {
    let mut cursor: Option<String> = None;
    for _ in 0..50 {
        let mut params = json!({"detail": "toolsAndAuthOnly"});
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        let page = client
            .request("mcpServerStatus/list", params, Duration::from_secs(30))
            .await
            .map_err(|e| {
                failed(format!(
                    "could not confirm that Codex MCP servers are off ({e}), so Freefall will not use this Codex"
                ))
            })?;
        let Some(data) = page.get("data").and_then(Value::as_array) else {
            return Err(failed(
                "could not confirm that Codex MCP servers are off (unexpected answer)",
            ));
        };
        for server in data {
            let name = server.get("name").and_then(Value::as_str);
            let has_tools = server.get("tools").is_some_and(crate::chatgpt::truthy);
            if !name.is_some_and(|n| disabled.contains(n)) || has_tools {
                let shown = match server.get("name") {
                    Some(Value::String(s)) => repr(s),
                    _ => "None".into(),
                };
                return Err(failed(format!(
                    "the Codex MCP server {shown} is still on, so Freefall will not use this Codex. Disable it in \
                     ~/.codex/config.toml"
                )));
            }
        }
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        if cursor.is_none() {
            return Ok(());
        }
    }
    Err(failed(
        "could not confirm that Codex MCP servers are off (too many pages)",
    ))
}

type Clients = HashMap<Vec<String>, Arc<CodexClient>>;

/// One app-server per command line. The lock is held while one starts, so
/// a request during a warm-up waits for it instead of starting a second.
static CLIENTS: LazyLock<tokio::sync::Mutex<Clients>> = LazyLock::new(Default::default);

/// The running app-server for `argv`, started (and checked) when needed.
/// A start that is dropped half-way leaves no process behind.
pub async fn shared_client(
    argv: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Result<Arc<CodexClient>, ProviderError> {
    let mut clients = CLIENTS.lock().await;
    if let Some(c) = clients.get(argv)
        && !c.is_closed()
    {
        return Ok(c.clone());
    }
    if let Some(old) = clients.remove(argv) {
        old.close().await;
    }
    let client = CodexClient::spawn(argv, cwd, env)?;
    let checked = async {
        client.start().await?;
        verify_no_mcp(&client, &super::launch::disabled_mcp_servers(argv)).await
    }
    .await;
    if let Err(e) = checked {
        client.close().await;
        return Err(e);
    }
    clients.insert(argv.to_vec(), client.clone());
    Ok(client)
}

/// Stop every app-server this process started (tests, shutdown).
pub async fn close_all() {
    let all: Vec<_> = CLIENTS.lock().await.drain().map(|(_, c)| c).collect();
    for c in all {
        c.close().await;
    }
}
