//! dexter-server wire format (protocol 106, `point/wire.py`): msgpack maps
//! over one WebSocket.
//!
//! Client to server: config, view, warmup, session_begin, instruction, obs,
//! session_end, keepalive. Server to client: server_config, view_set,
//! view_refused, warmup_done, session_ready, obs_ack, actions,
//! session_ended. Every map carries "type". Decoding is strict: anything
//! malformed is a [`WireError`], so a bad or hostile server cannot inject
//! odd values. Bytes and error texts match the Python client's
//! (`tests/wire_parity.rs`).

use rmpv::Value;
use rustfall_brain::point::Rect;

pub const PROTOCOL_VERSION: i64 = 106;
/// x, y (0..1 of the capture), left, right, scroll.
pub const STATE_WIDTH: usize = 5;
pub const ROW_WIDTH: usize = 5;
pub const MAX_ROWS: usize = 64;
pub const STEP_STATUSES: &[&str] = &["none", "complete", "impossible"];

/// The server sent something this client does not accept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError(pub String);

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WireError {}

fn err<T>(msg: impl Into<String>) -> Result<T, WireError> {
    Err(WireError(msg.into()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerConfig {
    pub control_hz: i64,
    pub request_stride: i64,
    pub images_per_request: i64,
    pub image_stride: i64,
    pub image_on_every_capture: bool,
    pub button_threshold: f64,
    pub cursor_deadzone: f64,
    pub scroll_threshold: f64,
    pub scroll_gain: f64,
    pub combine: String,
    pub model: Option<String>,
}

pub type Row = [f64; ROW_WIDTH];

#[derive(Clone, Debug, PartialEq)]
pub struct Actions {
    pub session_id: String,
    pub rows: Vec<Row>,
    pub first_frame_id: i64,
    pub read_frame_id: i64,
    pub inference_ms: f64,
    pub step_status: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    ServerConfig(ServerConfig),
    ViewSet(Rect),
    ViewRefused(String),
    WarmupDone,
    Keepalive,
    SessionReady(String),
    SessionEnded(String),
    ObsAck(String, i64),
    Actions(Actions),
}

impl Message {
    pub fn kind(&self) -> &'static str {
        match self {
            Message::ServerConfig(_) => "server_config",
            Message::ViewSet(_) => "view_set",
            Message::ViewRefused(_) => "view_refused",
            Message::WarmupDone => "warmup_done",
            Message::Keepalive => "keepalive",
            Message::SessionReady(_) => "session_ready",
            Message::SessionEnded(_) => "session_ended",
            Message::ObsAck(..) => "obs_ack",
            Message::Actions(_) => "actions",
        }
    }
}

/// `^[A-Za-z0-9_-]{1,64}$`
pub fn session_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// ------------------------------------------------------------------- encode
fn s(v: &str) -> Value {
    Value::from(v)
}

fn pack(kind: &str, fields: Vec<(&str, Value)>) -> Vec<u8> {
    let mut map = vec![(s("type"), s(kind))];
    map.extend(fields.into_iter().map(|(k, v)| (s(k), v)));
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, &Value::Map(map)).expect("writing to a Vec cannot fail");
    out
}

fn rect_map(r: Rect) -> Value {
    Value::Map(vec![
        (s("x"), Value::from(r.x)),
        (s("y"), Value::from(r.y)),
        (s("w"), Value::from(r.w)),
        (s("h"), Value::from(r.h)),
    ])
}

pub fn config(package_version: &str) -> Vec<u8> {
    pack(
        "config",
        vec![
            ("protocol_version", Value::from(PROTOCOL_VERSION)),
            ("package_version", s(package_version)),
            ("platform", s("macos")),
            ("features", Value::Array(vec![])),
        ],
    )
}

pub fn view(display: Rect, wanted: Rect) -> Vec<u8> {
    pack(
        "view",
        vec![("display", rect_map(display)), ("wanted", rect_map(wanted))],
    )
}

pub fn warmup(jpeg: &[u8]) -> Vec<u8> {
    pack("warmup", vec![("frame", Value::Binary(jpeg.to_vec()))])
}

/// session_begin or session_end.
pub fn session(kind: &str, session_id: &str) -> Result<Vec<u8>, String> {
    if !matches!(kind, "session_begin" | "session_end") || !session_id_ok(session_id) {
        return Err("bad session message".into());
    }
    Ok(pack(kind, vec![("session_id", s(session_id))]))
}

pub fn instruction(session_id: &str, text: &str, frame_id: i64) -> Result<Vec<u8>, String> {
    if text.trim().is_empty() {
        return Err("blank instruction".into());
    }
    Ok(pack(
        "instruction",
        vec![
            ("session_id", s(session_id)),
            ("text", s(text)),
            ("frame_id", Value::from(frame_id)),
        ],
    ))
}

pub fn obs(session_id: &str, jpeg: &[u8], state: &[f64; STATE_WIDTH], frame_id: i64, t: f64, request: bool) -> Vec<u8> {
    pack(
        "obs",
        vec![
            ("session_id", s(session_id)),
            ("frame", Value::Binary(jpeg.to_vec())),
            ("state", Value::Array(state.iter().map(|v| Value::F64(*v)).collect())),
            ("frame_id", Value::from(frame_id)),
            ("t", Value::F64(t)),
            ("request", Value::Boolean(request)),
        ],
    )
}

pub fn keepalive() -> Vec<u8> {
    pack("keepalive", vec![])
}

// ------------------------------------------------------------------- decode
/// Python's repr of a decoded value, for error texts.
pub fn repr(v: Option<&Value>) -> String {
    let Some(v) = v else { return "None".into() };
    match v {
        Value::Nil => "None".into(),
        Value::Boolean(b) => if *b { "True" } else { "False" }.into(),
        Value::Integer(i) => i.to_string(),
        Value::F32(f) => float_repr(f64::from(*f)),
        Value::F64(f) => float_repr(*f),
        Value::String(t) => match t.as_str() {
            Some(t) => rustfall_brain::commands::text::py_repr(t),
            None => "''".into(),
        },
        Value::Binary(b) => bytes_repr(b),
        Value::Array(a) => format!("[{}]", a.iter().map(|x| repr(Some(x))).collect::<Vec<_>>().join(", ")),
        Value::Map(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, x)| format!("{}: {}", repr(Some(k)), repr(Some(x))))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Ext(code, data) => format!("ExtType(code={code}, data={})", bytes_repr(data)),
    }
}

/// Python's repr of bytes.
fn bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = format!("b{quote}");
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            c if char::from(c) == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(char::from(c)),
            c => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push(quote);
    out
}

fn float_repr(f: f64) -> String {
    if f.is_nan() {
        "nan".into()
    } else if f.is_infinite() {
        if f > 0.0 { "inf" } else { "-inf" }.into()
    } else if f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

/// A map with str keys (the last of duplicate keys wins, as in a Python dict).
struct Map<'a>(&'a [(Value, Value)]);

impl<'a> Map<'a> {
    fn get(&self, name: &str) -> Option<&'a Value> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| k.as_str() == Some(name))
            .map(|(_, v)| v)
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Dict,
    List,
    Str,
    Bool,
    Int,
    Num,
}

fn is(v: &Value, kind: Kind) -> bool {
    match kind {
        Kind::Dict => v.is_map(),
        Kind::List => v.is_array(),
        Kind::Str => matches!(v, Value::String(t) if t.is_str()),
        Kind::Bool => v.is_bool(),
        Kind::Int => v.is_i64() || v.is_u64(),
        // isinstance(True, (int, float)): a bool passes here and fails as not finite.
        Kind::Num => v.is_bool() || v.is_i64() || v.is_u64() || v.is_f32() || v.is_f64(),
    }
}

fn field<'a>(raw: Option<&Map<'a>>, name: &str, kind: Kind) -> Result<&'a Value, WireError> {
    let Some(value) = raw.and_then(|m| m.get(name)) else {
        return err(format!("missing field '{name}'"));
    };
    if !is(value, kind) {
        return err(format!("field '{name}' has the wrong type"));
    }
    Ok(value)
}

fn as_map(v: &Value) -> Option<Map<'_>> {
    v.as_map().map(|m| Map(m.as_slice()))
}

fn int_of(v: &Value) -> i128 {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
        .unwrap_or(0)
}

fn int_in(raw: Option<&Map<'_>>, name: &str, low: i128, high: i128) -> Result<i64, WireError> {
    let v = int_of(field(raw, name, Kind::Int)?);
    if !(low..=high).contains(&v) {
        return err(format!("field '{name}' out of range"));
    }
    Ok(v as i64)
}

const SAFE: i128 = 1 << 53;

fn int(raw: Option<&Map<'_>>, name: &str) -> Result<i64, WireError> {
    int_in(raw, name, -SAFE, SAFE)
}

fn num_of(v: &Value) -> f64 {
    match v {
        Value::F32(f) => f64::from(*f),
        Value::F64(f) => *f,
        _ => int_of(v) as f64,
    }
}

fn num(raw: Option<&Map<'_>>, name: &str) -> Result<f64, WireError> {
    let value = field(raw, name, Kind::Num)?;
    let v = num_of(value);
    if value.is_bool() || !v.is_finite() {
        return err(format!("field '{name}' must be a finite number"));
    }
    Ok(v)
}

fn text<'a>(raw: Option<&Map<'a>>, name: &str) -> Result<&'a str, WireError> {
    Ok(field(raw, name, Kind::Str)?.as_str().unwrap_or_default())
}

fn sub<'a>(raw: Option<&Map<'a>>, name: &str) -> Result<Map<'a>, WireError> {
    Ok(as_map(field(raw, name, Kind::Dict)?).expect("checked to be a map"))
}

fn rect(raw: &Map<'_>) -> Result<Rect, WireError> {
    let lim = 1 << 20;
    let mut v = [0i64; 4];
    for (slot, k) in v.iter_mut().zip(["x", "y", "w", "h"]) {
        *slot = int_in(Some(raw), k, -lim, lim)?;
    }
    let r = Rect {
        x: v[0],
        y: v[1],
        w: v[2],
        h: v[3],
    };
    if r.w < 1 || r.h < 1 {
        return err("rect needs a positive size");
    }
    Ok(r)
}

fn session_id(raw: Option<&Map<'_>>) -> Result<String, WireError> {
    let sid = text(raw, "session_id")?;
    if !session_id_ok(sid) {
        return err("bad session id");
    }
    Ok(sid.to_string())
}

/// msgpack the way Python's `msgpack.unpackb(raw=False, strict_map_key=True)`
/// takes it: one whole value, valid UTF-8 strings, str or bytes map keys.
fn unpack(data: &[u8]) -> Option<Value> {
    let mut cur = data;
    let v = rmpv::decode::read_value(&mut cur).ok()?;
    if !cur.is_empty() || !valid(&v) {
        return None;
    }
    Some(v)
}

fn valid(v: &Value) -> bool {
    match v {
        Value::String(t) => t.is_str(),
        Value::Array(a) => a.iter().all(valid),
        Value::Map(m) => m
            .iter()
            .all(|(k, x)| (matches!(k, Value::String(_)) || k.is_bin()) && valid(k) && valid(x)),
        _ => true,
    }
}

/// One server message (binary WebSocket frame).
pub fn decode(data: &[u8]) -> Result<Message, WireError> {
    let Some(value) = unpack(data) else {
        return err("not msgpack");
    };
    let top = as_map(&value);
    let raw = top.as_ref();
    let kind = text(raw, "type")?;
    let m = top.as_ref().expect("a map: it has a type");
    match kind {
        "server_config" => {
            let pv = m.get("protocol_version");
            let ok = match pv {
                Some(Value::Boolean(_)) | None => false,
                Some(v @ (Value::F32(_) | Value::F64(_))) => num_of(v) == PROTOCOL_VERSION as f64,
                Some(v) if is(v, Kind::Int) => int_of(v) == i128::from(PROTOCOL_VERSION),
                Some(_) => false,
            };
            if !ok {
                return err(format!(
                    "server speaks protocol {}, this client {PROTOCOL_VERSION}",
                    repr(pv)
                ));
            }
            let sched = sub(raw, "image_schedule")?;
            let play = sub(raw, "play")?;
            let combine = sub(raw, "combine")?;
            let model = m.get("model").and_then(|v| v.as_str()).map(str::to_string);
            Ok(Message::ServerConfig(ServerConfig {
                control_hz: int_in(raw, "control_hz", 1, 240)?,
                request_stride: int_in(Some(&sched), "request_stride", 1, 1000)?,
                images_per_request: int_in(Some(&sched), "images_per_request", 1, 1000)?,
                image_stride: int_in(Some(&sched), "image_stride", 1, 1000)?,
                image_on_every_capture: field(Some(&sched), "image_on_every_capture", Kind::Bool)?
                    .as_bool()
                    .unwrap_or(false),
                button_threshold: num(Some(&play), "button_threshold")?,
                cursor_deadzone: num(Some(&play), "cursor_deadzone")?,
                scroll_threshold: num(Some(&play), "scroll_threshold")?,
                scroll_gain: num(Some(&play), "scroll_gain")?,
                combine: text(Some(&combine), "name")?.to_string(),
                model,
            }))
        }
        "view_set" => Ok(Message::ViewSet(rect(&sub(raw, "capture")?)?)),
        "view_refused" => Ok(Message::ViewRefused(text(raw, "reason")?.chars().take(300).collect())),
        "warmup_done" => Ok(Message::WarmupDone),
        "keepalive" => Ok(Message::Keepalive),
        "session_ready" => Ok(Message::SessionReady(session_id(raw)?)),
        "session_ended" => Ok(Message::SessionEnded(session_id(raw)?)),
        "obs_ack" => {
            let sid = session_id(raw)?;
            Ok(Message::ObsAck(sid, int(raw, "frame_id")?))
        }
        "actions" => {
            let rows = field(raw, "rows", Kind::List)?
                .as_array()
                .expect("checked to be a list");
            if !(1..=MAX_ROWS).contains(&rows.len()) {
                return err("actions need 1 to 64 rows");
            }
            let mut parsed = Vec::with_capacity(rows.len());
            for row in rows {
                let Some(items) = row.as_array().filter(|a| a.len() == ROW_WIDTH) else {
                    return err("an action row needs 5 values");
                };
                let mut out = [0.0; ROW_WIDTH];
                for (slot, v) in out.iter_mut().zip(items) {
                    let one = [(s("v"), v.clone())];
                    *slot = num(Some(&Map(&one)), "v")?;
                }
                parsed.push(out);
            }
            let status = m.get("step_status").filter(|v| !v.is_nil());
            let step_status = match status {
                None => None,
                Some(v) => match v.as_str().filter(|t| STEP_STATUSES.contains(t)) {
                    Some(t) if matches!(v, Value::String(_)) => Some(t.to_string()),
                    _ => return err(format!("unknown step_status {}", repr(Some(v)))),
                },
            };
            let out = Actions {
                session_id: session_id(raw)?,
                rows: parsed,
                first_frame_id: int(raw, "first_frame_id")?,
                read_frame_id: int(raw, "read_frame_id")?,
                inference_ms: num(raw, "inference_ms")?,
                step_status,
            };
            if out.first_frame_id <= out.read_frame_id {
                return err("first_frame_id must be after read_frame_id");
            }
            Ok(Message::Actions(out))
        }
        other => err(format!(
            "unexpected message {}",
            rustfall_brain::commands::text::py_repr(other)
        )),
    }
}
