//! `rustfall serve`: protocol v1 app sessions over WebSocket, the Rust port
//! of `src/freefall/server/`. Clients (the macOS app, the Rust Windows and
//! Linux clients) connect to ws://127.0.0.1:8765/v1/session.

mod call;
pub mod control;
pub mod hints;
pub mod hub;
pub mod live;
pub mod protocol;
pub mod routines;
pub mod session;
pub mod sink;

pub use hub::{Hub, serve};
pub use session::{Out, ServerConfig, Session, SessionError};
