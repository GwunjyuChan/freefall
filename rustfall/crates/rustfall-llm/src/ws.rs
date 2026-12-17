//! WebSockets to realtime providers (websockets' `connect` with
//! `config.ws_proxy`): remote hosts go through the system proxy (HTTP
//! CONNECT or SOCKS5), a loopback host never does, so a local server's key
//! and frames stay on this machine.

use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::SinkExt;
use futures_util::stream::{SplitSink, SplitStream};
use hyper_util::client::proxy::matcher::Matcher;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message, http};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub type WsSink = SplitSink<Ws, Message>;
pub type WsStream = SplitStream<Ws>;

/// Dial, proxy handshake, TLS and the WebSocket upgrade together.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// Frames are JPEG screens and audio chunks: allow big messages.
const MAX_MESSAGE: usize = 16 << 20;

/// How to reach a remote host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proxy {
    /// HTTP CONNECT; `auth` is a `Proxy-Authorization` value.
    Http {
        host: String,
        port: u16,
        auth: Option<String>,
    },
    /// SOCKS5 with the host name resolved by the proxy.
    Socks5 {
        host: String,
        port: u16,
        auth: Option<(String, String)>,
    },
}

/// `[::1]` -> `::1`.
fn bare(host: &str) -> &str {
    host.trim_start_matches('[').trim_end_matches(']')
}

fn env_first(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))
}

/// The system proxy for `host:port` (env vars, then the OS settings), or
/// None for a direct connection. Never a proxy for a loopback host.
pub fn system_proxy(host: &str, port: u16) -> Result<Option<Proxy>, String> {
    if rustfall_config::is_loopback(host) {
        return Ok(None);
    }
    let socks = env_first(&["SOCKS_PROXY", "socks_proxy"]);
    let no = env_first(&["NO_PROXY", "no_proxy"]).unwrap_or_default();
    pick_proxy(&Matcher::from_system(), socks.as_deref(), &no, host, port)
}

/// The proxy `matcher` picks for `host:port`; a `SOCKS_PROXY` setting
/// (which the matcher does not read) applies when it picks none.
pub fn pick_proxy(
    matcher: &Matcher,
    socks: Option<&str>,
    no_proxy: &str,
    host: &str,
    port: u16,
) -> Result<Option<Proxy>, String> {
    if rustfall_config::is_loopback(host) {
        return Ok(None);
    }
    let shown = if bare(host).contains(':') {
        format!("[{}]", bare(host))
    } else {
        host.to_string()
    };
    let uri: http::Uri = format!("https://{shown}:{port}")
        .parse()
        .map_err(|_| "the realtime host is not valid".to_string())?;
    let intercept = matcher.intercept(&uri).or_else(|| {
        socks.and_then(|s| {
            Matcher::builder()
                .all(s.to_string())
                .no(no_proxy.to_string())
                .build()
                .intercept(&uri)
        })
    });
    let Some(icpt) = intercept else { return Ok(None) };
    let proxy = icpt.uri();
    let scheme = proxy.scheme_str().unwrap_or("http").to_ascii_lowercase();
    let Some(phost) = proxy.host().map(|h| bare(h).to_string()) else {
        return Err("the proxy setting has no host".into());
    };
    match scheme.as_str() {
        "http" => Ok(Some(Proxy::Http {
            host: phost,
            port: proxy.port_u16().unwrap_or(80),
            auth: icpt.basic_auth().and_then(|v| v.to_str().ok()).map(str::to_string),
        })),
        "socks5" | "socks5h" => Ok(Some(Proxy::Socks5 {
            host: phost,
            port: proxy.port_u16().unwrap_or(1080),
            auth: icpt.raw_auth().map(|(u, p)| (u.to_string(), p.to_string())),
        })),
        other => Err(format!(
            "Live cannot use a {other}:// proxy; set an http:// or socks5:// proxy"
        )),
    }
}

fn io_text(e: &std::io::Error) -> String {
    format!("OSError: {e}")
}

async fn tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    TcpStream::connect((bare(host), port)).await.map_err(|e| io_text(&e))
}

/// A TCP stream to `host:port`, tunnelled through `proxy` when given.
pub async fn dial(host: &str, port: u16, proxy: Option<&Proxy>) -> Result<TcpStream, String> {
    match proxy {
        None => tcp(host, port).await,
        Some(Proxy::Http {
            host: ph,
            port: pp,
            auth,
        }) => {
            let mut s = tcp(ph, *pp).await?;
            let target = if bare(host).contains(':') {
                format!("[{}]:{port}", bare(host))
            } else {
                format!("{host}:{port}")
            };
            let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
            if let Some(a) = auth {
                req.push_str(&format!("Proxy-Authorization: {a}\r\n"));
            }
            req.push_str("\r\n");
            s.write_all(req.as_bytes()).await.map_err(|e| io_text(&e))?;
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if head.len() > 8192 {
                    return Err("the proxy sent an overlong answer to CONNECT".into());
                }
                let n = s.read(&mut byte).await.map_err(|e| io_text(&e))?;
                if n == 0 {
                    return Err("the proxy closed the connection during CONNECT".into());
                }
                head.push(byte[0]);
            }
            let status = String::from_utf8_lossy(&head);
            let line = status.lines().next().unwrap_or("").trim().to_string();
            let code = line.split_whitespace().nth(1).unwrap_or("");
            if code != "200" {
                let line: String = line.chars().take(100).collect();
                return Err(format!("the proxy refused CONNECT: {line}"));
            }
            Ok(s)
        }
        Some(Proxy::Socks5 {
            host: ph,
            port: pp,
            auth,
        }) => {
            let mut s = tcp(ph, *pp).await?;
            socks5(&mut s, host, port, auth.as_ref()).await?;
            Ok(s)
        }
    }
}

async fn socks5(s: &mut TcpStream, host: &str, port: u16, auth: Option<&(String, String)>) -> Result<(), String> {
    let io = |e: std::io::Error| io_text(&e);
    let hello: &[u8] = if auth.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] };
    s.write_all(hello).await.map_err(io)?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply).await.map_err(io)?;
    if reply[0] != 5 {
        return Err("the SOCKS proxy does not speak SOCKS5".into());
    }
    match (reply[1], auth) {
        (0, _) => {}
        (2, Some((user, pass))) => {
            if user.len() > 255 || pass.len() > 255 {
                return Err("the SOCKS proxy login is too long".into());
            }
            let mut msg = vec![1, user.len() as u8];
            msg.extend_from_slice(user.as_bytes());
            msg.push(pass.len() as u8);
            msg.extend_from_slice(pass.as_bytes());
            s.write_all(&msg).await.map_err(io)?;
            let mut ok = [0u8; 2];
            s.read_exact(&mut ok).await.map_err(io)?;
            if ok[1] != 0 {
                return Err("the SOCKS proxy refused the login".into());
            }
        }
        _ => return Err("the SOCKS proxy refused our login methods".into()),
    }
    let mut req = vec![5, 1, 0];
    match bare(host).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            req.push(1);
            req.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            req.push(4);
            req.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            if host.len() > 255 {
                return Err("the realtime host name is too long".into());
            }
            req.push(3);
            req.push(host.len() as u8);
            req.extend_from_slice(host.as_bytes());
        }
    }
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.map_err(io)?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await.map_err(io)?;
    if head[1] != 0 {
        return Err(format!(
            "the SOCKS proxy could not reach {host}:{port} (code {})",
            head[1]
        ));
    }
    let rest = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n).await.map_err(io)?;
            usize::from(n[0])
        }
        _ => return Err("the SOCKS proxy sent a bad answer".into()),
    };
    let mut skip = vec![0u8; rest + 2];
    s.read_exact(&mut skip).await.map_err(io)?;
    Ok(())
}

/// The text of a failed WebSocket open.
pub fn ws_error(e: &tungstenite::Error) -> String {
    match e {
        tungstenite::Error::Http(resp) => {
            format!("server rejected WebSocket connection: HTTP {}", resp.status().as_u16())
        }
        tungstenite::Error::Io(e) => io_text(e),
        other => other.to_string().chars().take(200).collect(),
    }
}

/// Open `url` (ws:// or wss://) with `headers`, through the system proxy
/// when the host is remote.
pub async fn open(url: &str, headers: &[(&str, &str)]) -> Result<Ws, String> {
    let (host, port) = host_port(url)?;
    let proxy = system_proxy(&host, port)?;
    open_via(url, headers, proxy.as_ref()).await
}

fn host_port(url: &str) -> Result<(String, u16), String> {
    let u = url::Url::parse(url).map_err(|_| "the realtime URL is not valid".to_string())?;
    let host = match u.host() {
        Some(url::Host::Domain(d)) => d.to_string(),
        Some(url::Host::Ipv4(ip)) => ip.to_string(),
        Some(url::Host::Ipv6(ip)) => ip.to_string(),
        None => return Err("the realtime URL has no host".into()),
    };
    let port = u.port_or_known_default().ok_or("the realtime URL has no port")?;
    Ok((host, port))
}

/// [`open`] with the proxy chosen by the caller.
pub async fn open_via(url: &str, headers: &[(&str, &str)], proxy: Option<&Proxy>) -> Result<Ws, String> {
    let (host, port) = host_port(url)?;
    let mut req = url
        .into_client_request()
        .map_err(|_| "the realtime URL is not valid".to_string())?;
    for (name, value) in headers {
        let value: http::HeaderValue = value
            .parse()
            .map_err(|_| format!("the {name} header is not a valid header value"))?;
        let name: http::HeaderName = name.parse().map_err(|_| "bad header name".to_string())?;
        req.headers_mut().insert(name, value);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let opened = async {
        let stream = dial(&host, port, proxy).await?;
        let _ = stream.set_nodelay(true);
        tokio_tungstenite::client_async_tls_with_config(req, stream, Some(config), None)
            .await
            .map(|(ws, _)| ws)
            .map_err(|e| ws_error(&e))
    };
    match tokio::time::timeout(OPEN_TIMEOUT, opened).await {
        Ok(r) => r,
        Err(_) => Err("TimeoutError: the realtime server did not answer".into()),
    }
}

/// The sending half of a provider socket, shared by every sender. Empty
/// before `connect`, after `close`, and while a socket is being replaced.
pub struct Link {
    what: &'static str,
    /// Wait (up to 5 s) for a replacement socket instead of failing.
    wait_rotation: bool,
    sink: tokio::sync::Mutex<Option<WsSink>>,
    closed: AtomicBool,
    last_send: Mutex<Option<Instant>>,
}

impl Link {
    /// `what`: "Gemini Live", "Realtime" (for "... WebSocket is not connected").
    pub fn new(what: &'static str, wait_rotation: bool) -> Self {
        Self {
            what,
            wait_rotation,
            sink: tokio::sync::Mutex::new(None),
            closed: AtomicBool::new(false),
            last_send: Mutex::new(None),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Use `sink` from now on (closing any old one).
    pub async fn set(&self, sink: WsSink) {
        self.closed.store(false, Ordering::SeqCst);
        let old = self.sink.lock().await.replace(sink);
        if let Some(mut old) = old {
            let _ = old.close().await;
        }
    }

    /// Drop the socket for a replacement: senders wait for [`Link::set`].
    pub async fn detach(&self) {
        let old = self.sink.lock().await.take();
        if let Some(mut old) = old {
            let _ = old.close().await;
        }
    }

    /// Close for good: every later send fails.
    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.detach().await;
    }

    /// When the provider last got anything from us.
    pub fn last_send(&self) -> Option<Instant> {
        *self.last_send.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn touch(&self) {
        *self.last_send.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    pub async fn send(&self, payload: &Value) -> Result<(), String> {
        let text = payload.to_string();
        let tries = if self.wait_rotation { 50 } else { 0 };
        for attempt in 0..=tries {
            if !self.is_closed() {
                let mut guard = self.sink.lock().await;
                if let Some(sink) = guard.as_mut() {
                    sink.send(Message::text(text))
                        .await
                        .map_err(|e| format!("{} WebSocket send failed: {}", self.what, ws_error(&e)))?;
                    drop(guard);
                    self.touch();
                    return Ok(());
                }
            }
            if self.is_closed() || attempt == tries {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(format!("{} WebSocket is not connected", self.what))
    }
}

/// Truthiness of a JSON value as Python sees it.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `str(v)` for the scalars providers send.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// `str(a or b or fallback)`.
pub fn first_truthy(vals: &[Option<&Value>], fallback: &str) -> String {
    vals.iter()
        .find(|v| truthy(**v))
        .and_then(|v| v.map(py_str))
        .unwrap_or_else(|| fallback.to_string())
}

/// `int(v or 0)` for token counts.
pub fn count(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_f64().map(|f| f.max(0.0) as u64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}
