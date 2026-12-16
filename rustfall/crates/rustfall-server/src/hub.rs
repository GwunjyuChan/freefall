//! The WebSocket listener: one session per connection on `/v1/session`
//! (`server/__init__.py` Hub).

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};

use crate::protocol::{MAX_MESSAGE, PATH};
use crate::session::{Out, ServerConfig, Session};

/// How long a client has to send `session.create`.
pub const CREATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Accept connections until the listener fails.
pub async fn serve(listener: TcpListener, cfg: Arc<ServerConfig>) -> std::io::Result<()> {
    Hub::new(cfg).serve(listener).await
}

/// The open sessions of one listener.
pub struct Hub {
    pub cfg: Arc<ServerConfig>,
    sessions: Mutex<Vec<Weak<Session>>>,
}

impl Hub {
    pub fn new(cfg: Arc<ServerConfig>) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            sessions: Mutex::default(),
        })
    }

    /// The sessions that are open now, oldest first.
    pub fn sessions(&self) -> Vec<Arc<Session>> {
        let mut list = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    }

    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            let _ = stream.set_nodelay(true);
            let hub = self.clone();
            tokio::spawn(async move { hub.connection(stream).await });
        }
    }

    /// One connection: the handshake, `session.create`, then events until it closes.
    pub async fn connection(&self, stream: TcpStream) {
        connection(stream, self).await
    }
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
}

async fn connection(stream: TcpStream, hub: &Hub) {
    let path = Arc::new(Mutex::new(String::new()));
    let seen = path.clone();
    // Browsers always send Origin: a web page must never drive this brain.
    // The apps and the Rust clients send none.
    let check = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        *seen.lock().unwrap_or_else(|e| e.into_inner()) = req.uri().path().to_string();
        if req.headers().contains_key("origin") {
            let mut refuse = ErrorResponse::new(Some("origin not allowed".into()));
            *refuse.status_mut() = StatusCode::FORBIDDEN;
            return Err(refuse);
        }
        Ok(resp)
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async_with_config(stream, check, Some(config())).await else {
        return; // a port check or a plain HTTP request: nothing to say
    };
    let (mut write, mut read) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    let writer = tokio::spawn(async move {
        while let Some(out) = rx.recv().await {
            let (msg, last) = match out {
                Out::Text(t) => (Message::text(t), false),
                Out::Binary(b) => (Message::binary(b), false),
                Out::Close(code, reason) => (
                    Message::Close(Some(CloseFrame {
                        code: CloseCode::from(code),
                        reason: reason.into(),
                    })),
                    true,
                ),
            };
            if write.send(msg).await.is_err() || last {
                break;
            }
        }
        let _ = write.close().await;
    });
    let policy = |why: &str| Out::Close(1008, why.to_string());
    let p = path.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if p != PATH {
        let _ = tx.send(policy("expected /v1/session"));
        drop(tx);
        let _ = writer.await;
        return;
    }
    let session = Session::new(hub.cfg.clone(), tx.clone());
    let created = match tokio::time::timeout(CREATE_TIMEOUT, read.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<Value>(t.as_str()) {
            Ok(v) if v.get("type").and_then(Value::as_str) == Some("session.create") => match v.get("data") {
                Some(Value::Object(d)) => session.create(d).is_ok(),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    };
    if created {
        hub.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&session));
        while let Some(msg) = read.next().await {
            let result = match msg {
                Ok(Message::Text(t)) => session.receive_text(t.as_str()).await,
                Ok(Message::Binary(b)) => session.media(&b),
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => Ok(()),
            };
            if let Err(e) = result {
                session.emit_error(e.code(), &e.message());
            }
        }
    } else {
        let _ = tx.send(policy("invalid session.create or missing consent"));
    }
    session.close().await;
    drop(session);
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}
