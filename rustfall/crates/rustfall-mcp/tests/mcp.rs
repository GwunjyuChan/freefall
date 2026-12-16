//! `rustfall mcp` against the Python server's tool list and results
//! (rustfall/scripts/gen_mcp_fixtures.py), its control-channel client, and
//! its local HTTP transport.

use std::sync::{Arc, Mutex};

use rustfall_mcp::{Bridge, CallFuture, ControlBridge, call_tool, handle, handle_text, http, tools};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

fn fixtures() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Records each request and answers with one reply or error.
struct Scripted {
    calls: Mutex<Vec<Value>>,
    reply: Mutex<Result<Value, String>>,
}

impl Default for Scripted {
    fn default() -> Self {
        Self {
            calls: Mutex::default(),
            reply: Mutex::new(Ok(json!({}))),
        }
    }
}

impl Bridge for Scripted {
    fn call<'a>(&'a self, op: &'a str, args: Map<String, Value>) -> CallFuture<'a> {
        let mut req = Map::new();
        req.insert("op".into(), json!(op));
        req.extend(args);
        self.calls.lock().unwrap().push(Value::Object(req));
        let reply = self.reply.lock().unwrap().clone();
        Box::pin(async move { reply })
    }
}

#[tokio::test]
async fn tool_results_match_python() {
    let f = fixtures();
    let bridge = Scripted::default();
    for c in f["cases"].as_array().unwrap() {
        bridge.calls.lock().unwrap().clear();
        *bridge.reply.lock().unwrap() = match c.get("error") {
            Some(e) => Err(e.as_str().unwrap().into()),
            None => Ok(c["reply"].clone()),
        };
        let args = c["arguments"].as_object().unwrap();
        let got = call_tool(&bridge, c["tool"].as_str().unwrap(), args).await;
        assert_eq!(got, c["result"], "{}", c["tool"]);
        assert_eq!(Value::from(bridge.calls.lock().unwrap().clone()), c["requests"], "{c}");
    }
    for c in f["invalid"].as_array().unwrap() {
        bridge.calls.lock().unwrap().clear();
        let got = call_tool(
            &bridge,
            c["tool"].as_str().unwrap(),
            c["arguments"].as_object().unwrap(),
        )
        .await;
        assert_eq!(got["isError"], true, "{c}");
        assert!(bridge.calls.lock().unwrap().is_empty(), "{c}");
    }
}

#[tokio::test]
async fn the_session_handshake_matches_python() {
    let f = fixtures();
    let bridge = Scripted::default();
    let versions: Vec<&str> = f["protocol_versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(rustfall_mcp::PROTOCOL_VERSIONS, versions.as_slice());
    assert_eq!(rustfall_mcp::LATEST_PROTOCOL_VERSION, f["latest_protocol_version"]);
    for (asked, answered) in [
        ("2025-03-26", "2025-03-26"),
        ("2099-01-01", rustfall_mcp::LATEST_PROTOCOL_VERSION),
    ] {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                         "params": {"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
        let r = handle(&bridge, &msg).await.unwrap();
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], answered);
        assert_eq!(r["result"]["capabilities"], f["capabilities"]);
        assert_eq!(r["result"]["serverInfo"]["name"], f["server_name"]);
    }
    let list = handle(&bridge, &json!({"jsonrpc": "2.0", "id": "a", "method": "tools/list"}))
        .await
        .unwrap();
    assert_eq!(&list["result"]["tools"], tools());
    assert_eq!(list["id"], "a");
    let ping = handle(&bridge, &json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}))
        .await
        .unwrap();
    assert_eq!(ping["result"], json!({}));
    // Notifications get no reply.
    assert!(
        handle(
            &bridge,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .await
        .is_none()
    );
    let unknown = handle(&bridge, &json!({"jsonrpc": "2.0", "id": 3, "method": "sampling/x"}))
        .await
        .unwrap();
    assert_eq!(unknown["error"]["code"], -32601);
    let bad = handle_text(&bridge, "{not json").await.unwrap();
    assert_eq!(bad["error"]["code"], -32700);
    let call = handle(
        &bridge,
        &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                                       "params": {"name": "freefall_stop"}}),
    )
    .await
    .unwrap();
    assert_eq!(call["result"]["isError"], false);
    let no_name = handle(
        &bridge,
        &json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {}}),
    )
    .await
    .unwrap();
    assert_eq!(no_name["error"]["code"], -32602);
}

/// A control channel that answers each request with `reply` (plus what it
/// got) and hands the request back.
async fn control(reply: Value) -> (u16, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let (tx, reply) = (tx.clone(), reply.clone());
            tokio::spawn(async move {
                let mut sock = BufReader::new(sock);
                let mut line = String::new();
                sock.read_line(&mut line).await.unwrap();
                let _ = tx.send(serde_json::from_str::<Value>(&line).unwrap());
                sock.get_mut().write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            });
        }
    });
    (port, rx)
}

fn endpoint(dir: &std::path::Path, port: u16, token: &str) -> ControlBridge {
    let path = dir.join("control-8765.json");
    std::fs::write(&path, json!({"port": port, "token": token}).to_string()).unwrap();
    ControlBridge { path, port: 8765 }
}

#[tokio::test]
async fn the_windows_channel_carries_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let (port, mut seen) = control(json!({"value": [{"id": 1}]})).await;
    let bridge = endpoint(dir.path(), port, "t0ken");
    let mut args = Map::new();
    args.insert("id".into(), json!(1));
    assert_eq!(bridge.call("task_status", args).await.unwrap(), json!([{"id": 1}]));
    assert_eq!(
        seen.recv().await.unwrap(),
        json!({"op": "task_status", "id": 1, "token": "t0ken"})
    );

    let (port, _) = control(json!({"error": "busy, stop the active task first"})).await;
    let e = endpoint(dir.path(), port, "t")
        .call("stop", Map::new())
        .await
        .unwrap_err();
    assert_eq!(e, "busy, stop the active task first");

    // A token from an older run, an app that is not connected, no brain.
    let (port, _) = control(json!({"error": "unauthorized"})).await;
    let e = endpoint(dir.path(), port, "old")
        .call("tasks", Map::new())
        .await
        .unwrap_err();
    assert!(e.starts_with("no Freefall brain is running on port 8765"), "{e}");
    let (port, _) = control(json!({"offline": true})).await;
    let e = endpoint(dir.path(), port, "t")
        .call("tasks", Map::new())
        .await
        .unwrap_err();
    assert!(e.starts_with("no app is connected to the brain on port 8765"), "{e}");
    let missing = ControlBridge {
        path: dir.path().join("control-1.json"),
        port: 1,
    };
    let e = missing.call("tasks", Map::new()).await.unwrap_err();
    assert!(e.starts_with("no Freefall brain is running on port 1"), "{e}");
}

#[cfg(unix)]
#[tokio::test]
async fn the_unix_channel_sends_no_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control-8765.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let mut sock = BufReader::new(sock);
        let mut line = String::new();
        sock.read_line(&mut line).await.unwrap();
        sock.get_mut().write_all(b"{\"value\": null}\n").await.unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    });
    let bridge = ControlBridge {
        path: path.clone(),
        port: 8765,
    };
    assert_eq!(bridge.call("stop", Map::new()).await.unwrap(), Value::Null);
    assert_eq!(server.await.unwrap(), json!({"op": "stop"}));
    std::fs::remove_file(&path).unwrap();
    let e = bridge.call("stop", Map::new()).await.unwrap_err();
    assert!(e.starts_with("no Freefall brain is running"), "{e}");
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef-x";

async fn http_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let bridge: Arc<dyn Bridge> = Arc::new(Scripted {
        calls: Mutex::default(),
        reply: Mutex::new(Ok(json!({"stopped": true}))),
    });
    tokio::spawn(async move { http::serve(listener, bridge, TOKEN).await });
    port
}

/// (status, headers, body) for one raw request.
async fn send(port: u16, request: String) -> (u16, String, String) {
    let mut sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    sock.write_all(request.as_bytes()).await.unwrap();
    let mut out = String::new();
    sock.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_string(), body.to_string())
}

fn post(port: u16, body: &str, auth: Option<&str>, extra: &str) -> String {
    let auth = auth.map_or(String::new(), |a| format!("Authorization: {a}\r\n"));
    format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}{extra}Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn http_needs_the_token_and_a_local_page() {
    assert!(http::check_token(Some("short")).is_err());
    assert!(http::check_token(Some(&format!("{TOKEN} space"))).is_err());
    assert!(http::check_token(None).is_err());
    assert_eq!(http::check_token(Some(TOKEN)).unwrap(), TOKEN);
    assert_eq!(
        http::check_addr("0.0.0.0:8766").unwrap_err(),
        "MCP HTTP requires 127.0.0.1"
    );
    assert_eq!(http::check_addr("127.0.0.1:8766").unwrap(), ("127.0.0.1".into(), 8766));

    let port = http_server().await;
    let bearer = format!("Bearer {TOKEN}");
    let ping = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
    let (status, head, _) = send(port, post(port, ping, None, "")).await;
    assert_eq!(status, 401);
    assert!(head.contains("WWW-Authenticate: Bearer"));
    assert_eq!(send(port, post(port, ping, Some("Bearer nope"), "")).await.0, 401);
    let twice = format!("Authorization: {bearer}\r\n");
    assert_eq!(send(port, post(port, ping, Some(&bearer), &twice)).await.0, 401);
    let page = "Origin: https://example.com\r\n";
    assert_eq!(send(port, post(port, ping, Some(&bearer), page)).await.0, 403);
    let local = format!("Origin: http://localhost:{port}\r\n");
    assert_eq!(send(port, post(port, ping, Some(&bearer), &local)).await.0, 200);
    let rebound = post(port, ping, Some(&bearer), "").replace("Host: 127.0.0.1", "Host: evil.example.com");
    assert_eq!(send(port, rebound).await.0, 421);
    let get = format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: {bearer}\r\n\r\n");
    assert_eq!(send(port, get).await.0, 405);
    let other = post(port, ping, Some(&bearer), "").replace("POST /mcp", "POST /other");
    assert_eq!(send(port, other).await.0, 404);
    let text = post(port, ping, Some(&bearer), "").replace("application/json\r\nAccept", "text/plain\r\nAccept");
    assert_eq!(send(port, text).await.0, 415);
}

#[tokio::test]
async fn http_answers_json_rpc() {
    let port = http_server().await;
    let bearer = format!("Bearer {TOKEN}");
    let (status, head, body) = send(
        port,
        post(port, r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#, Some(&bearer), ""),
    )
    .await;
    assert_eq!(status, 200);
    assert!(head.contains("Content-Type: application/json"));
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"jsonrpc": "2.0", "id": 7, "result": {}})
    );
    let call = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"freefall_stop","arguments":{}}}"#;
    let (_, _, body) = send(port, post(port, call, Some(&bearer), "")).await;
    let reply: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(reply["result"]["content"][0]["text"], "{\n  \"stopped\": true\n}");
    let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let (status, _, body) = send(port, post(port, note, Some(&bearer), "")).await;
    assert_eq!((status, body.as_str()), (202, ""));
}
