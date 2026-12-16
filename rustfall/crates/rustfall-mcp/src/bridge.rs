//! Tool calls to the running brain over its control channel (`Bridge` in
//! mcp/__init__.py): one JSON request per connection, one JSON reply.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::{Bridge, CallFuture};

/// A reply line is at most this long (a frame travels base64 in it).
pub const MAX_REPLY: usize = 16 << 20;

/// The brain's control channel: a unix socket on macOS and Linux, a
/// loopback port plus a token from a JSON file on Windows.
pub struct ControlBridge {
    pub path: PathBuf,
    pub port: u16,
}

impl ControlBridge {
    /// The channel of the brain on FREEFALL_PORT (default 8765).
    pub fn for_port(port: u16) -> std::io::Result<Self> {
        Ok(Self {
            path: rustfall_server::control::find_control_path(port)?,
            port,
        })
    }

    fn not_running(&self) -> String {
        format!(
            "no Freefall brain is running on port {}: open the Freefall app or run `rustfall serve` \
             (Rustfall has no screen capture of its own yet)",
            self.port
        )
    }

    async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(stream: S, request: &Value) -> std::io::Result<Value> {
        let mut stream = BufReader::new(stream);
        stream.get_mut().write_all(format!("{request}\n").as_bytes()).await?;
        stream.get_mut().flush().await?;
        let mut line = Vec::new();
        let mut limited = (&mut stream).take(MAX_REPLY as u64);
        limited.read_until(b'\n', &mut line).await?;
        serde_json::from_slice(&line).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// (TCP port, token) from the Windows endpoint file, or None.
    fn endpoint(path: &Path) -> Option<(u16, String)> {
        let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let port = u16::try_from(v.get("port")?.as_u64()?).ok()?;
        Some((port, v.get("token")?.as_str()?.to_string()))
    }

    /// The reply, or None when no brain answers.
    async fn ask(&self, mut request: Map<String, Value>) -> Result<Option<Value>, String> {
        let reply = if self.path.extension().is_some_and(|e| e == "json") {
            let Some((port, token)) = Self::endpoint(&self.path) else {
                return Ok(None);
            };
            let connect = tokio::net::TcpStream::connect(("127.0.0.1", port));
            let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(5), connect).await else {
                return Ok(None);
            };
            request.insert("token".into(), Value::String(token));
            let reply = Self::exchange(stream, &Value::Object(request))
                .await
                .map_err(|e| format!("the brain's control channel failed: {e}"))?;
            // An endpoint file from an older run.
            if reply.get("error").and_then(Value::as_str) == Some("unauthorized") {
                return Ok(None);
            }
            reply
        } else {
            #[cfg(unix)]
            {
                let stream = match tokio::net::UnixStream::connect(&self.path).await {
                    Ok(s) => s,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                        ) =>
                    {
                        return Ok(None);
                    }
                    Err(e) => return Err(format!("cannot reach the brain's control channel: {e}")),
                };
                Self::exchange(stream, &Value::Object(request))
                    .await
                    .map_err(|e| format!("the brain's control channel failed: {e}"))?
            }
            #[cfg(not(unix))]
            return Ok(None);
        };
        if reply.get("offline") == Some(&Value::Bool(true)) {
            // The Python server runs its own screen-capturing session then.
            return Err(format!(
                "no app is connected to the brain on port {}: open the Freefall app, or connect a client to \
                 `rustfall serve` (Rustfall has no screen capture of its own yet)",
                self.port
            ));
        }
        if let Some(e) = reply.get("error") {
            return Err(e.as_str().map_or_else(|| e.to_string(), str::to_string));
        }
        Ok(reply.get("value").cloned())
    }
}

impl Bridge for ControlBridge {
    fn call<'a>(&'a self, op: &'a str, args: Map<String, Value>) -> CallFuture<'a> {
        Box::pin(async move {
            let mut request = Map::new();
            request.insert("op".into(), Value::String(op.into()));
            request.extend(args);
            self.ask(request).await?.ok_or_else(|| self.not_running())
        })
    }
}
