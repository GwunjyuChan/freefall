//! Streamable HTTP on 127.0.0.1 (`LocalHTTP` in mcp/__init__.py): stateless
//! JSON-RPC over POST /mcp, every request with `Authorization: Bearer
//! $FREEFALL_MCP_TOKEN`. Replies are plain JSON (no event stream); each
//! connection carries one request.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::{Bridge, MAX_MESSAGE, handle_text};

/// The request line and headers are at most this long.
const MAX_HEAD: usize = 64 << 10;

/// The token from FREEFALL_MCP_TOKEN, if it is strong enough.
pub fn check_token(token: Option<&str>) -> Result<String, String> {
    let t = token.unwrap_or_default();
    if t.chars().count() < 32 || !t.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return Err("Set FREEFALL_MCP_TOKEN to a random token (32+ printable ASCII characters, no spaces)".into());
    }
    Ok(t.to_string())
}

/// host:port for --http; only 127.0.0.1.
pub fn check_addr(addr: &str) -> Result<(String, u16), String> {
    let (host, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| format!("--http must be 127.0.0.1:PORT, got {addr:?}"))?;
    if host != "127.0.0.1" {
        return Err("MCP HTTP requires 127.0.0.1".into());
    }
    let port = port
        .parse()
        .map_err(|_| format!("--http must be 127.0.0.1:PORT, got {addr:?}"))?;
    Ok((host.into(), port))
}

/// Constant time for equal lengths.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

impl Request {
    fn all(&self, name: &str) -> Vec<&[u8]> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
            .collect()
    }

    fn header(&self, name: &str) -> Option<String> {
        self.all(name)
            .first()
            .map(|v| String::from_utf8_lossy(v).trim().to_string())
    }
}

/// Read one request, or the status to refuse it with.
async fn read_request(sock: &mut TcpStream) -> Result<Request, u16> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let split = loop {
        let n = sock.read(&mut chunk).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(431);
        }
    };
    let head = std::str::from_utf8(&buf[..split]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let mut headers = Vec::new();
    for line in lines {
        let (k, v) = line.split_once(':').ok_or(400u16)?;
        headers.push((k.trim().to_string(), v.trim().as_bytes().to_vec()));
    }
    let mut req = Request {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or_default().to_string(),
        headers,
        body: buf[split + 4..].to_vec(),
    };
    if req.header("transfer-encoding").is_some() {
        return Err(411);
    }
    let len: usize = match req.header("content-length") {
        None => 0,
        Some(v) => v.parse().map_err(|_| 400u16)?,
    };
    if len > MAX_MESSAGE {
        return Err(413);
    }
    while req.body.len() < len {
        let n = sock.read(&mut chunk).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        req.body.extend_from_slice(&chunk[..n]);
    }
    req.body.truncate(len);
    Ok(req)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

async fn respond(sock: &mut TcpStream, status: u16, extra: &str, content_type: &str, body: &str) {
    let ct = if body.is_empty() {
        String::new()
    } else {
        format!("Content-Type: {content_type}\r\n")
    };
    let head = format!(
        "HTTP/1.1 {status} {}\r\n{extra}{ct}Content-Length: {}\r\nConnection: close\r\n\r\n",
        reason(status),
        body.len()
    );
    let _ = sock.write_all(head.as_bytes()).await;
    let _ = sock.write_all(body.as_bytes()).await;
    let _ = sock.shutdown().await;
}

/// A browser page must not reach the server through DNS rebinding: the Host
/// is this machine, and an Origin, when sent, is a local page.
fn local_host(value: &str, port: u16) -> bool {
    ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|h| value == *h || value == format!("{h}:{port}"))
}

fn local_origin(value: &str) -> bool {
    ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|o| value == *o || value.strip_prefix(o).is_some_and(|rest| rest.starts_with(':')))
}

async fn serve_one(mut sock: TcpStream, bridge: Arc<dyn Bridge>, expected: Arc<Vec<u8>>, port: u16) {
    let req = match tokio::time::timeout(Duration::from_secs(30), read_request(&mut sock)).await {
        Ok(Ok(r)) => r,
        Ok(Err(status)) => return respond(&mut sock, status, "", "text/plain", reason(status)).await,
        Err(_) => return,
    };
    let auth = req.all("authorization");
    if auth.len() != 1 || !same(auth[0], &expected) {
        return respond(&mut sock, 401, "WWW-Authenticate: Bearer\r\n", "text/plain", "").await;
    }
    if !req.header("host").is_some_and(|h| local_host(&h, port)) {
        return respond(&mut sock, 421, "", "text/plain", "Invalid Host header").await;
    }
    if req.header("origin").is_some_and(|o| !local_origin(&o)) {
        return respond(&mut sock, 403, "", "text/plain", "Invalid Origin header").await;
    }
    if req.path != "/mcp" && req.path != "/mcp/" {
        return respond(&mut sock, 404, "", "text/plain", "Not Found").await;
    }
    if req.method != "POST" {
        return respond(&mut sock, 405, "Allow: POST\r\n", "text/plain", "Method Not Allowed").await;
    }
    let json_body = req.header("content-type").is_some_and(|c| {
        c.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/json")
    });
    if !json_body {
        return respond(
            &mut sock,
            415,
            "",
            "text/plain",
            "Unsupported Media Type: Content-Type must be application/json",
        )
        .await;
    }
    if let Some(accept) = req.header("accept")
        && !accept.contains("application/json")
        && !accept.contains("*/*")
    {
        return respond(
            &mut sock,
            406,
            "",
            "text/plain",
            "Not Acceptable: Client must accept application/json",
        )
        .await;
    }
    let text = String::from_utf8_lossy(&req.body);
    match handle_text(bridge.as_ref(), &text).await {
        Some(reply) => respond(&mut sock, 200, "", "application/json", &Value::to_string(&reply)).await,
        None => respond(&mut sock, 202, "", "text/plain", "").await,
    }
}

/// Serve MCP on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, bridge: Arc<dyn Bridge>, token: &str) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let expected = Arc::new(format!("Bearer {token}").into_bytes());
    loop {
        let (sock, _) = listener.accept().await?;
        tokio::spawn(serve_one(sock, bridge.clone(), expected.clone(), port));
    }
}
