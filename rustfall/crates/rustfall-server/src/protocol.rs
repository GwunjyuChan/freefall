//! Protocol v1 framing (`protocol/freefall-protocol.v1.json`): JSON
//! envelopes in text frames, media in binary frames behind a 13-byte header.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

pub const PATH: &str = "/v1/session";
/// `>BdI`: kind, client timestamp, sequence number.
pub const HEADER_BYTES: usize = 13;
pub const SCREEN_FRAME: u8 = 1;
pub const AUDIO_IN: u8 = 2;
pub const VOICE_OUT: u8 = 3;
/// What the brain calls itself in `session.created` (clients check it).
pub const BRAIN: &str = "freefall/0.2";
pub const MODES: &[&str] = &["dry-run", "background", "drive", "guide"];
/// Largest message a client may send (8 MiB, as the Python brain).
pub const MAX_MESSAGE: usize = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaHeader {
    pub kind: u8,
    pub ts: f64,
    pub seq: u32,
}

/// Split a binary frame into its header and payload.
pub fn parse_media(msg: &[u8]) -> Option<(MediaHeader, &[u8])> {
    if msg.len() < HEADER_BYTES {
        return None;
    }
    let ts = f64::from_be_bytes(msg[1..9].try_into().ok()?);
    let seq = u32::from_be_bytes(msg[9..13].try_into().ok()?);
    Some((MediaHeader { kind: msg[0], ts, seq }, &msg[HEADER_BYTES..]))
}

pub fn pack_media(h: MediaHeader, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_BYTES + payload.len());
    out.push(h.kind);
    out.extend_from_slice(&h.ts.to_be_bytes());
    out.extend_from_slice(&h.seq.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// 32 hex digits, different every call (event, session and confirm ids).
pub fn hex_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let half = |salt: u64| {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(n);
        h.write_u128(nanos);
        h.write_u64(salt);
        h.finish()
    };
    format!("{:016x}{:016x}", half(1), half(2))
}

/// One brain-to-client event.
pub fn envelope(kind: &str, session: &str, ts: f64, data: Value) -> String {
    json!({
        "type": kind,
        "id": format!("evt_{}", hex_id()),
        "session": session,
        "ts": ts,
        "data": data,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_header_round_trips() {
        let h = MediaHeader {
            kind: SCREEN_FRAME,
            ts: 12.5,
            seq: 7,
        };
        let msg = pack_media(h, b"jpeg");
        assert_eq!(msg.len(), HEADER_BYTES + 4);
        assert_eq!(&msg[..9], &[1, 0x40, 0x29, 0, 0, 0, 0, 0, 0]);
        assert_eq!(parse_media(&msg), Some((h, &b"jpeg"[..])));
        assert_eq!(parse_media(&msg[..12]), None);
    }

    #[test]
    fn ids_differ() {
        let (a, b) = (hex_id(), hex_id());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
