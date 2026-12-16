//! `rustfall mcp` (`src/freefall/mcp/`): the running brain's tools for MCP
//! clients, over stdio or streamable HTTP on 127.0.0.1.
//!
//! Every tool goes to the brain the app (or `rustfall serve`) runs, through
//! its owner-only control channel. The Python server starts a brain of its
//! own with screen capture when none is running; Rustfall has no screen
//! capture of its own yet (M5), so it says that no brain is running.
//!
//! The tool list (`src/tools.json`) and every result are the Python
//! server's, byte for byte (rustfall/scripts/gen_mcp_fixtures.py).

pub mod bridge;
pub mod http;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::LazyLock;

use rustfall_brain::decide::structured::py_dumps;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub use bridge::ControlBridge;

/// The protocol versions this server speaks, oldest first.
pub const PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SERVER_NAME: &str = "freefall";
/// A JSON-RPC message is at most this long.
pub const MAX_MESSAGE: usize = 8 << 20;

static TOOLS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("tools.json")).expect("tools.json is JSON"));

/// The tools, as `tools/list` returns them.
pub fn tools() -> &'static Value {
    &TOOLS
}

pub type CallFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;

/// Where tool calls go: one control request (`op` plus arguments) and its
/// value, or the error text the brain gave.
pub trait Bridge: Send + Sync {
    fn call<'a>(&'a self, op: &'a str, args: Map<String, Value>) -> CallFuture<'a>;
}

const MODES: &[&str] = &["dry-run", "background", "drive", "guide"];
const KINDS: &[&str] = &["predicate", "choice", "score"];

/// Arguments as the tool's pydantic model reads them, or why not.
struct Args<'a>(&'a Map<String, Value>);

impl Args<'_> {
    fn get(&self, k: &str) -> Option<&Value> {
        self.0.get(k)
    }

    fn string(&self, k: &str) -> Result<String, String> {
        match self.get(k) {
            None => Err(format!("{k}: Field required")),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(format!("{k}: Input should be a valid string")),
        }
    }

    fn opt_string(&self, k: &str) -> Result<Value, String> {
        match self.get(k) {
            None | Some(Value::Null) => Ok(Value::Null),
            Some(Value::String(s)) => Ok(json!(s)),
            Some(_) => Err(format!("{k}: Input should be a valid string")),
        }
    }

    fn mode(&self, k: &str, required: bool) -> Result<Value, String> {
        match self.get(k) {
            None if required => Err(format!("{k}: Field required")),
            None | Some(Value::Null) if !required => Ok(Value::Null),
            Some(Value::String(m)) if MODES.contains(&m.as_str()) => Ok(json!(m)),
            _ => Err(format!(
                "{k}: Input should be 'dry-run', 'background', 'drive' or 'guide'"
            )),
        }
    }

    /// pydantic's lax integer: whole numbers, whole floats, booleans and
    /// numeric strings.
    fn int(&self, k: &str) -> Result<Value, String> {
        let bad = || format!("{k}: Input should be a valid integer");
        match self.get(k) {
            None => Err(format!("{k}: Field required")),
            Some(v) => lax_int(v).map(Value::from).ok_or_else(bad),
        }
    }

    fn lines(&self, k: &str) -> Result<Value, String> {
        match self.get(k) {
            None => Err(format!("{k}: Field required")),
            Some(Value::Array(a)) if a.iter().all(Value::is_string) => Ok(Value::Array(a.clone())),
            Some(_) => Err(format!("{k}: Input should be a valid list of strings")),
        }
    }
}

fn lax_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.fract() == 0.0 && f.abs() < 9.2e18)
                .map(|f| f as i64)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// One `Decision` (name, kind, instructions, options, levels), every field
/// present as pydantic's model_dump writes it.
fn decision(v: &Value) -> Result<Value, String> {
    let q = Args(v.as_object().ok_or("questions: Input should be a valid dictionary")?);
    let kind = match q.get("kind") {
        Some(Value::String(k)) if KINDS.contains(&k.as_str()) => k.clone(),
        None => return Err("kind: Field required".into()),
        Some(_) => return Err("kind: Input should be 'predicate', 'choice' or 'score'".into()),
    };
    let options = match q.get("options") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => Value::Array(a.clone()),
        Some(_) => return Err("options: Input should be a valid list of strings".into()),
    };
    let levels = match q.get("levels") {
        None | Some(Value::Null) => Value::Null,
        Some(v) => match lax_int(v) {
            Some(l) if (2..=10).contains(&l) => json!(l),
            Some(_) => return Err("levels: Input should be between 2 and 10".into()),
            None => return Err("levels: Input should be a valid integer".into()),
        },
    };
    Ok(
        json!({"name": q.string("name")?, "kind": kind, "instructions": q.string("instructions")?,
              "options": options, "levels": levels}),
    )
}

/// A control request: its op and arguments.
type Op = (&'static str, Map<String, Value>);

/// What a tool sends, or why its arguments are refused; None for a tool
/// that is not listed.
fn request(tool: &str, args: &Map<String, Value>) -> Option<Result<Op, String>> {
    if !tools().as_array()?.iter().any(|t| t["name"] == tool) {
        return None;
    }
    let a = Args(args);
    let obj = |v: Value| match v {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let out = (|| -> Result<Op, String> {
        Ok(match tool {
            "freefall_observe" => ("observe", Map::new()),
            "freefall_run_task" => (
                "run_task",
                obj(json!({"text": a.string("text")?, "mode": a.mode("mode", false)?,
                           "provider": a.opt_string("provider")?, "decider": a.opt_string("decider")?})),
            ),
            "freefall_task_status" => ("task_status", obj(json!({"id": a.int("id")?}))),
            "freefall_tasks" => ("tasks", Map::new()),
            "freefall_act" => ("act", obj(json!({"lines": a.lines("lines")?}))),
            "freefall_point" => {
                let i = a.string("instruction")?;
                let quoted = i.replace('\\', "\\\\").replace('"', "\\\"");
                ("act", obj(json!({"lines": [format!("point \"{quoted}\"")]})))
            }
            "freefall_decide" => {
                let qs = match a.get("questions") {
                    None => return Err("questions: Field required".into()),
                    Some(Value::Array(qs)) => qs.iter().map(decision).collect::<Result<Vec<_>, _>>()?,
                    Some(_) => return Err("questions: Input should be a valid list".into()),
                };
                ("decide", obj(json!({"questions": qs})))
            }
            "freefall_stop" => ("stop", Map::new()),
            "freefall_set_mode" => ("set_mode", obj(json!({"mode": a.mode("mode", true)?}))),
            _ => unreachable!("listed tools only"),
        })
    })();
    Some(out)
}

/// pydantic_core.to_json(value, indent=2): non-ASCII kept as is.
fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).expect("JSON")
}

/// FastMCP's content for a tool's return value: a string as is, a list item
/// by item, anything else as indented JSON.
fn content(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Null => {}
        Value::String(s) => out.push(json!({"type": "text", "text": s})),
        Value::Array(items) => items.iter().for_each(|i| content(i, out)),
        other => out.push(json!({"type": "text", "text": pretty(other)})),
    }
}

/// Tools whose result is also structured (`-> list[...]` in Python).
const LISTS: &[&str] = &["freefall_tasks", "freefall_act", "freefall_point", "freefall_decide"];

fn tool_error(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}

/// `tools/call`: the CallToolResult for `tool` with `args`.
pub async fn call_tool(bridge: &dyn Bridge, tool: &str, args: &Map<String, Value>) -> Value {
    let (op, req) = match request(tool, args) {
        None => return tool_error(format!("Unknown tool: {tool}")),
        Some(Err(why)) => {
            return tool_error(format!(
                "Error executing tool {tool}: 1 validation error for {tool}Arguments\n{why}"
            ));
        }
        Some(Ok(r)) => r,
    };
    let value = match bridge.call(op, req).await {
        Ok(v) => v,
        Err(e) => return tool_error(format!("Error executing tool {tool}: {e}")),
    };
    if tool == "freefall_observe" {
        let mut data = match value {
            Value::Object(m) => m,
            _ => return tool_error(format!("Error executing tool {tool}: no frame in the reply")),
        };
        let Some(Value::String(jpeg)) = data.shift_remove("jpeg") else {
            return tool_error(format!("Error executing tool {tool}: no frame in the reply"));
        };
        return json!({"content": [
            {"type": "text", "text": py_dumps(&Value::Object(data))},
            {"type": "image", "data": jpeg, "mimeType": "image/jpeg"},
        ], "isError": false});
    }
    let mut items = Vec::new();
    content(&value, &mut items);
    if LISTS.contains(&tool) {
        json!({"content": items, "structuredContent": {"result": value}, "isError": false})
    } else {
        json!({"content": items, "isError": false})
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The reply to one JSON-RPC message; None for a notification or a response.
pub async fn handle(bridge: &dyn Bridge, msg: &Value) -> Option<Value> {
    let Some(m) = msg.as_object() else {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    };
    let method = m.get("method").and_then(Value::as_str);
    let id = match m.get("id") {
        None => return None, // a notification, or a response to a request we never send
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        Some(_) => return Some(rpc_error(Value::Null, -32600, "Invalid Request")),
    };
    let Some(method) = method else {
        return Some(rpc_error(id, -32600, "Invalid Request"));
    };
    let empty = Map::new();
    let params = m.get("params").and_then(Value::as_object).unwrap_or(&empty);
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if PROTOCOL_VERSIONS.contains(&asked) {
                asked
            } else {
                LATEST_PROTOCOL_VERSION
            };
            json!({
                "protocolVersion": version,
                "capabilities": {
                    "experimental": {},
                    "prompts": {"listChanged": false},
                    "resources": {"subscribe": false, "listChanged": false},
                    "tools": {"listChanged": false},
                },
                "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "prompts/list" => json!({"prompts": []}),
        "resources/list" => json!({"resources": []}),
        "resources/templates/list" => json!({"resourceTemplates": []}),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_error(id, -32602, "Invalid params: tools/call needs a tool name"));
            };
            let args = match params.get("arguments") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(a)) => a.clone(),
                Some(_) => return Some(rpc_error(id, -32602, "Invalid params: arguments must be an object")),
            };
            call_tool(bridge, name, &args).await
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The reply to one line of text (a JSON-RPC message), if any.
pub async fn handle_text(bridge: &dyn Bridge, text: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(_)) => Some(rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: batches are not supported",
        )),
        Ok(msg) => handle(bridge, &msg).await,
        Err(_) => Some(rpc_error(Value::Null, -32700, "Parse error")),
    }
}

/// MCP over stdio: one JSON-RPC message per line, until stdin closes.
/// Messages are answered as they finish, so a ping is never stuck behind a
/// slow tool call.
pub async fn serve_stdio(bridge: Arc<dyn Bridge>) -> std::io::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let out = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut running = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let (bridge, out) = (bridge.clone(), out.clone());
        running.spawn(async move {
            if let Some(reply) = handle_text(bridge.as_ref(), &line).await {
                let mut out = out.lock().await;
                out.write_all(format!("{reply}\n").as_bytes()).await?;
                out.flush().await?;
            }
            std::io::Result::Ok(())
        });
        while let Some(done) = running.try_join_next() {
            done.map_err(std::io::Error::other)??;
        }
    }
    while let Some(done) = running.join_next().await {
        done.map_err(std::io::Error::other)??;
    }
    Ok(())
}
