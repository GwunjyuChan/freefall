//! The owner-only local control channel (`server/__init__.py`): `freefall
//! mcp` sends one JSON request per connection and reads one JSON reply.
//!
//! POSIX uses a unix socket in ~/.freefall (0700). Windows uses a loopback
//! TCP port; its port and a random per-run token go to
//! ~/.freefall/control-<port>.json, protected by the user profile's ACLs,
//! and every request must carry that token.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::hub::Hub;

/// A request line is at most this long (the Python brain reads with a 256 KiB limit).
pub const MAX_REQUEST: usize = 256 << 10;

fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// ~/.freefall, created private, or an error when someone else could write to it.
pub fn control_dir() -> std::io::Result<PathBuf> {
    let dir = home()
        .ok_or_else(|| std::io::Error::other("no home directory"))?
        .join(".freefall");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let mut info = std::fs::symlink_metadata(&dir)?;
        if info.uid() == uid && info.mode() & 0o077 != 0 && info.mode() & 0o022 == 0 {
            // Made earlier under the default umask: others could read it but
            // never write to it, so nothing can have been planted.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            info = std::fs::symlink_metadata(&dir)?;
        }
        if !info.is_dir() || info.uid() != uid || info.mode() & 0o077 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "~/.freefall must be private (0700)",
            ));
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Where a client finds the control channel of the brain on `port`. Unlike
/// [`control_path`] it never creates ~/.freefall: no folder, no brain.
pub fn find_control_path(port: u16) -> std::io::Result<PathBuf> {
    let dir = home()
        .ok_or_else(|| std::io::Error::other("no home directory"))?
        .join(".freefall");
    if !dir.exists() {
        let ext = if cfg!(windows) { "json" } else { "sock" };
        return Ok(dir.join(format!("control-{port}.{ext}")));
    }
    control_path(port)
}

/// Where the control channel for the brain on `port` lives.
pub fn control_path(port: u16) -> std::io::Result<PathBuf> {
    let ext = if cfg!(windows) { "json" } else { "sock" };
    Ok(control_dir()?.join(format!("control-{port}.{ext}")))
}

/// Constant-time comparison for the Windows token.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// One request and its reply.
pub async fn handle<S: AsyncRead + AsyncWrite + Unpin>(hub: &Hub, stream: S, token: Option<&str>) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let read = tokio::time::timeout(
        Duration::from_secs(5),
        (&mut reader).take(MAX_REQUEST as u64 + 1).read_until(b'\n', &mut line),
    )
    .await;
    let result = match read {
        Ok(Ok(_)) if line.len() <= MAX_REQUEST => answer(hub, &line, token).await,
        _ => json!({"error": "control request failed"}),
    };
    let mut stream = reader.into_inner();
    let mut out = result.to_string().into_bytes();
    out.push(b'\n');
    let _ = stream.write_all(&out).await;
    let _ = stream.shutdown().await;
}

async fn answer(hub: &Hub, line: &[u8], token: Option<&str>) -> Value {
    let Ok(Value::Object(mut req)) = serde_json::from_slice::<Value>(line) else {
        return json!({"error": "control request failed"});
    };
    if let Some(token) = token {
        // Windows loopback port: anyone on this machine can connect.
        let presented = req.remove("token");
        if !presented
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|p| same(p, token))
        {
            return json!({"error": "unauthorized"});
        }
    }
    let sessions = hub.sessions();
    match sessions.as_slice() {
        [] => json!({"offline": true}),
        [s] => {
            let op = match req.remove("op") {
                Some(Value::String(op)) => op,
                _ => return json!({"error": "unknown operation"}),
            };
            match s.call(&op, req).await {
                Ok(v) => json!({"value": v}),
                Err(e) => json!({"error": e}),
            }
        }
        _ => json!({"error": "connect only one app for MCP control"}),
    }
}

/// The running control channel; its socket or endpoint file goes away with it.
pub struct Control {
    path: PathBuf,
    task: JoinHandle<()>,
}

impl Control {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A loopback TCP control port whose port and token go to `path` (JSON).
/// The channel on Windows; any OS can run it.
pub async fn start_tcp(hub: Arc<Hub>, path: PathBuf) -> std::io::Result<Control> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| std::io::Error::other(e.to_string()))?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    // Written beside the target, then moved over it: a reader never sees half a file.
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, json!({"port": port, "token": token}).to_string())?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (hub, token) = (hub.clone(), token.clone());
            tokio::spawn(async move { handle(&hub, stream, Some(&token)).await });
        }
    });
    Ok(Control { path, task })
}

/// A unix socket control channel at `path`.
#[cfg(unix)]
pub async fn start_unix(hub: Arc<Hub>, path: PathBuf) -> std::io::Result<Control> {
    // A socket left by a brain that did not exit cleanly.
    if std::fs::symlink_metadata(&path).is_ok_and(|m| {
        use std::os::unix::fs::FileTypeExt;
        m.file_type().is_socket()
    }) {
        std::fs::remove_file(&path)?;
    }
    let listener = tokio::net::UnixListener::bind(&path)?;
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let hub = hub.clone();
            tokio::spawn(async move { handle(&hub, stream, None).await });
        }
    });
    Ok(Control { path, task })
}

/// The control channel for the brain listening on `port`.
pub async fn start(hub: Arc<Hub>, port: u16) -> std::io::Result<Control> {
    let path = control_path(port)?;
    #[cfg(unix)]
    return start_unix(hub, path).await;
    #[cfg(not(unix))]
    return start_tcp(hub, path).await;
}

/// The arguments of a control request, without `op`.
pub type Args = Map<String, Value>;
