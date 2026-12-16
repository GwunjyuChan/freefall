//! DexterPointer (`point/dexter.py`): a fast pointer lane backed by a
//! dexter-server.
//!
//! The planner hands over one short instruction (`Click the "Apply"
//! button`). This client streams the target app's frames and a virtual
//! cursor to a dexter-server (local MLX on a Mac, or a GPU box) at the
//! server's control rate, asks for a step every few frames, and turns each
//! step into Freefall command lines that the caller dispatches through the
//! safety gate and the client.
//!
//! Privacy: frames come only from the session ring, which the client fills
//! with target-app frames masked to that app's windows. The session never
//! builds a pointer outside Private mode (whole-screen capture). An optional
//! guard box refuses any frame lit outside it before it leaves the brain.
//!
//! The cursor Dexter sees is virtual: the last point this lane commanded. In
//! background mode the real pointer never moves, so a small arrow is drawn
//! at the virtual point on each frame sent, like the cursor Dexter was
//! trained to see.

use std::collections::{HashMap, VecDeque};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{FutureExt, SinkExt, StreamExt};
use image::{ImageFormat, Rgb, RgbImage};
use rustfall_brain::point::{Dispatch, PointFuture, PointResult, Pointer, Rect, ShouldStop};
use rustfall_brain::screen::{FrameSource, ScreenFrame};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message as WsMessage};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::gestures::{Lane, classify, presses_twice, to_px};
use crate::wire::{self, Actions, Message, Row, ServerConfig};

/// What Dexter's own client sends.
pub const JPEG_QUALITY: u8 = 50;
pub const LIT: u8 = 24;
/// The first MLX forward pass compiles kernels.
pub const WARMUP_TIMEOUT: Duration = Duration::from_secs(240);
pub const STEP_TIMEOUT: Duration = Duration::from_secs(10);
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const CURSOR: [(i64, i64); 7] = [(0, 0), (0, 17), (4, 13), (7, 20), (10, 19), (7, 12), (12, 12)];
const PRESSES: &[&str] = &["click", "double", "drag", "scroll"];

/// Refuses a frame (JPEG) before it leaves the brain.
pub type Guard = Arc<dyn Fn(&[u8]) -> Result<(), String> + Send + Sync>;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Tx = SplitSink<Ws, WsMessage>;
type Rx = SplitStream<Ws>;
/// The JPEG sent for a (frame seq, virtual cursor) pair.
type Encoded = ((u64, (i64, i64)), Vec<u8>);

// ------------------------------------------------------------------ URLs
/// The parts of `urllib.parse.urlsplit` that the URL checks read.
struct Split {
    scheme: String,
    netloc: String,
    path: String,
    query: String,
    fragment: String,
}

fn urlsplit(url: &str) -> Result<Split, ()> {
    // Python strips leading C0 controls and spaces and drops tabs and newlines.
    let cleaned: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let url = cleaned.as_str();
    let mut rest = url;
    let mut scheme = String::new();
    if let Some(i) = url.find(':') {
        let cand = &url[..i];
        let mut chars = cand.chars();
        if chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            scheme = cand.to_ascii_lowercase();
            rest = &url[i + 1..];
        }
    }
    let mut netloc = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = after[..end].to_string();
        rest = &after[end..];
        if netloc.contains('[') != netloc.contains(']') {
            return Err(()); // "Invalid IPv6 URL"
        }
        if netloc.contains('[') {
            let inner = netloc.split_once('[').map_or("", |(_, r)| r);
            let host = inner.split_once(']').map_or(inner, |(h, _)| h);
            let future = host.strip_prefix('v').is_some_and(|r| {
                r.split_once('.').is_some_and(|(hex, rest)| {
                    !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) && !rest.is_empty()
                })
            });
            if !future && host.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(()); // not an IPv6 (or IPvFuture) address
            }
        }
    }
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Ok(Split {
        scheme,
        netloc,
        path: path.into(),
        query: query.into(),
        fragment: fragment.into(),
    })
}

impl Split {
    fn has_userinfo(&self) -> bool {
        self.netloc.contains('@')
    }

    /// Lowercased host, without port or IPv6 brackets; None when empty.
    fn hostname(&self) -> Option<String> {
        let host = self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h);
        let name = if let Some(r) = host.strip_prefix('[') {
            r.split_once(']').map_or(r, |(h, _)| h)
        } else {
            host.split_once(':').map_or(host, |(h, _)| h)
        };
        (!name.is_empty()).then(|| name.to_lowercase())
    }
}

/// Validate a dexter-server URL. Errors never echo the URL: it may hold a secret.
pub fn check_url(url: &str) -> Result<String, String> {
    let Ok(parts) = urlsplit(url) else {
        return Err("dexter url is not a valid URL".into());
    };
    // First, so no later error can print a URL that carries a key.
    let head = url.split_once("/ws").map_or(url, |(h, _)| h);
    if parts.has_userinfo() || head.contains('@') {
        return Err("dexter url must not carry a user or password; set FREEFALL_DEXTER_KEY instead".into());
    }
    if !matches!(parts.scheme.as_str(), "ws" | "wss") || parts.hostname().is_none() {
        let got = if parts.scheme.is_empty() { "none" } else { &parts.scheme };
        return Err(format!(
            "dexter url must be ws:// or wss://host:port/ws (got scheme {})",
            rustfall_brain::commands::text::py_repr(got)
        ));
    }
    if parts.path != "/ws" || !parts.query.is_empty() || !parts.fragment.is_empty() {
        return Err("dexter-server speaks on the /ws path only".into());
    }
    Ok(url.to_string())
}

/// localhost, or a loopback IP address (Python's `ipaddress.is_loopback`).
pub fn is_loopback(host: Option<&str>) -> bool {
    let Some(host) = host.filter(|h| !h.is_empty()) else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// ws:// to a host other than this machine: frames would cross the network unencrypted.
pub fn cleartext_remote(url: &str) -> bool {
    urlsplit(url).is_ok_and(|p| p.scheme == "ws" && !is_loopback(p.hostname().as_deref()))
}

// ------------------------------------------------------------------ frames
/// PIL's RGB to L.
fn luma(p: &Rgb<u8>) -> u8 {
    ((u32::from(p[0]) * 19595 + u32::from(p[1]) * 38470 + u32::from(p[2]) * 7471 + 0x8000) >> 16) as u8
}

/// The box (x0, y0, x1, y1) around every lit pixel, or None on a black frame.
pub fn lit_bbox(img: &RgbImage) -> Option<(u32, u32, u32, u32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if luma(p) > LIT {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
        }
    }
    (x0 != u32::MAX).then_some((x0, y0, x1, y1))
}

pub fn decode_jpeg(jpeg: &[u8]) -> Result<RgbImage, String> {
    image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
        .map(|i| i.to_rgb8())
        .map_err(|e| e.to_string())
}

/// Share of lit pixels outside `bx` (x0, y0, x1, y1, inclusive) in frame
/// pixels (`privacy.lit_outside`).
pub fn lit_outside(img: &RgbImage, bx: (i64, i64, i64, i64)) -> f64 {
    let (x0, y0, x1, y1) = bx;
    let (w, h) = (i64::from(img.width()), i64::from(img.height()));
    let mut lit = 0u64;
    for (x, y, p) in img.enumerate_pixels() {
        let (x, y) = (i64::from(x), i64::from(y));
        let inside = (x0..=x1).contains(&x) && (y0..=y1).contains(&y);
        if !inside && luma(p) > LIT {
            lit += 1;
        }
    }
    let inside = (x1.min(w - 1) - x0.max(0) + 1).max(0) * (y1.min(h - 1) - y0.max(0) + 1).max(0);
    lit as f64 / (w * h - inside).max(1) as f64
}

/// `privacy.check` against a box: refuse a frame lit more than 2% outside it.
pub fn box_guard(bx: (i64, i64, i64, i64)) -> Guard {
    Arc::new(move |jpeg: &[u8]| {
        let img = decode_jpeg(jpeg)?;
        let frac = lit_outside(&img, bx);
        if frac > 0.02 {
            return Err(format!(
                "frame shows content outside the target app ({:.1}% lit); refusing to continue",
                frac * 100.0
            ));
        }
        Ok(())
    })
}

/// Fill a polygon (even-odd at pixel centres), then outline it.
fn draw_cursor(img: &mut RgbImage, at: (i64, i64)) {
    let pts: Vec<(f64, f64)> = CURSOR
        .iter()
        .map(|&(dx, dy)| ((at.0 + dx) as f64, (at.1 + dy) as f64))
        .collect();
    let (w, h) = (i64::from(img.width()), i64::from(img.height()));
    let mut put = |x: i64, y: i64, c: [u8; 3]| {
        if (0..w).contains(&x) && (0..h).contains(&y) {
            img.put_pixel(x as u32, y as u32, Rgb(c));
        }
    };
    let (ymin, ymax) = pts
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    for y in ymin as i64..=ymax as i64 {
        let cy = y as f64 + 0.5;
        let mut xs: Vec<f64> = Vec::new();
        for i in 0..pts.len() {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            if (a.1 <= cy) != (b.1 <= cy) {
                xs.push(a.0 + (cy - a.1) * (b.0 - a.0) / (b.1 - a.1));
            }
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.chunks(2) {
            if let [l, r] = pair {
                for x in (l - 0.5).ceil() as i64..=(r - 0.5).floor() as i64 {
                    put(x, y, [255, 255, 255]);
                }
            }
        }
    }
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs()).max(1.0) as i64;
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            put(
                (a.0 + (b.0 - a.0) * t).round() as i64,
                (a.1 + (b.1 - a.1) * t).round() as i64,
                [0, 0, 0],
            );
        }
    }
}

// ------------------------------------------------------------------ pacing
/// Request pacing, ported from Dexter's step player.
#[derive(Debug, Default)]
pub struct Steps {
    pub stride: i64,
    pub last_request: Option<i64>,
    pub awaiting: bool,
    pub request_after: i64,
    pub steps_end: i64,
    /// (frame_id, row) to report as state.
    pub rows: VecDeque<(i64, Row)>,
}

impl Steps {
    pub fn new(stride: i64) -> Self {
        Self {
            stride,
            ..Self::default()
        }
    }

    pub fn due(&self, frame: i64) -> bool {
        match self.last_request {
            None => true,
            Some(last) => !self.awaiting && frame >= self.request_after && frame - last >= self.stride,
        }
    }

    pub fn requested(&mut self, frame: i64) {
        self.last_request = Some(frame);
        self.awaiting = true;
    }

    pub fn take(&mut self, actions: &Actions, frame: i64) {
        let start = frame.max(self.steps_end);
        let n = actions.rows.len() as i64;
        let end = start + n;
        self.steps_end = end;
        self.awaiting = false;
        let offset = actions.first_frame_id - actions.read_frame_id;
        self.request_after = if presses_twice(&actions.rows, 0.5) {
            end
        } else {
            start + 1.max(n - offset)
        };
        self.rows
            .extend(actions.rows.iter().enumerate().map(|(i, r)| (start + i as i64, *r)));
    }
}

// ------------------------------------------------------------------ errors
/// Why a run ended early, before it is a [`PointResult`].
enum Fail {
    /// A PointerError or WireError: its text is the detail.
    Pointer(String),
    /// The connection broke.
    Conn(String),
}

impl From<wire::WireError> for Fail {
    fn from(e: wire::WireError) -> Self {
        Fail::Pointer(e.0)
    }
}

impl Fail {
    fn detail(self) -> String {
        match self {
            Fail::Pointer(s) => s.chars().take(300).collect(),
            Fail::Conn(s) => format!("dexter-server connection: {s}"),
        }
    }
}

fn ws_fail(e: tungstenite::Error) -> Fail {
    Fail::Conn(match e {
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => "ConnectionClosed".into(),
        tungstenite::Error::Io(e) => format!("{:?}", e.kind()),
        other => other.to_string().chars().take(200).collect(),
    })
}

async fn recv(rx: &mut Rx) -> Result<Message, Fail> {
    loop {
        match rx.next().await {
            None => return Err(Fail::Conn("ConnectionClosed".into())),
            Some(Err(e)) => return Err(ws_fail(e)),
            Some(Ok(WsMessage::Binary(b))) => return Ok(wire::decode(&b)?),
            Some(Ok(WsMessage::Text(_))) => return Err(Fail::Pointer("expected a binary message".into())),
            Some(Ok(WsMessage::Close(_))) => return Err(Fail::Conn("ConnectionClosed".into())),
            Some(Ok(_)) => continue, // ping, pong
        }
    }
}

async fn expect(rx: &mut Rx, kinds: &[&str], timeout: Duration) -> Result<Message, Fail> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let missing = || {
            let mut k = kinds.to_vec();
            k.sort_unstable();
            Fail::Pointer(format!(
                "no {} from dexter-server in {:.0} s",
                k.join("/"),
                timeout.as_secs_f64()
            ))
        };
        if left.is_zero() {
            return Err(missing());
        }
        let msg = tokio::time::timeout(left, recv(rx)).await.map_err(|_| missing())??;
        let kind = msg.kind();
        if kinds.contains(&kind) {
            return Ok(msg);
        }
        if !matches!(kind, "obs_ack" | "keepalive" | "actions") {
            return Err(Fail::Pointer(format!("unexpected {kind} from dexter-server")));
        }
    }
}

async fn send(tx: &mut Tx, data: Vec<u8>) -> Result<(), Fail> {
    tx.send(WsMessage::Binary(data.into())).await.map_err(ws_fail)
}

// ------------------------------------------------------------------ pointer
pub struct DexterPointer {
    pub url: String,
    pub key: Option<String>,
    pub max_seconds: f64,
    /// Clicks, double clicks, right clicks and drags per instruction.
    pub max_presses: u32,
    pub max_scrolls: u32,
    pub guard: Option<Guard>,
    pub draw_cursor: bool,
    pub package_version: String,
}

impl DexterPointer {
    pub fn new(url: &str, key: Option<String>) -> Result<Self, String> {
        Ok(Self {
            url: check_url(url)?,
            key,
            max_seconds: 20.0,
            max_presses: 2,
            max_scrolls: 10,
            guard: None,
            draw_cursor: true,
            package_version: format!("rustfall-{}", env!("CARGO_PKG_VERSION")),
        })
    }

    async fn open(&self) -> Result<Ws, String> {
        let mut req = self.url.as_str().into_client_request().map_err(|e| e.to_string())?;
        if let Some(key) = &self.key {
            let value = format!("Bearer {key}").parse().map_err(|_| "bad key".to_string())?;
            req.headers_mut().insert("Authorization", value);
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(1 << 20))
            .max_frame_size(Some(1 << 20));
        match tokio::time::timeout(
            OPEN_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(req, Some(config), true),
        )
        .await
        {
            Err(_) => Err("TimeoutError".into()),
            Ok(Err(tungstenite::Error::Io(e))) => Err(format!("{:?}", e.kind())),
            Ok(Err(e)) => Err(e.to_string().chars().take(200).collect()),
            Ok(Ok((ws, _))) => Ok(ws),
        }
    }

    /// Decode one ring frame after the guard passed it.
    fn source(&self, frame: &ScreenFrame) -> Result<RgbImage, String> {
        if let Some(g) = &self.guard {
            g(&frame.image.jpeg)?;
        }
        decode_jpeg(&frame.image.jpeg)
    }

    fn encode(&self, img: &RgbImage, capture: Rect, cursor: Option<(i64, i64)>) -> Vec<u8> {
        let mut crop = image::imageops::crop_imm(
            img,
            capture.x as u32,
            capture.y as u32,
            capture.w as u32,
            capture.h as u32,
        )
        .to_image();
        if self.draw_cursor
            && let Some((cx, cy)) = cursor
        {
            draw_cursor(&mut crop, (cx - capture.x, cy - capture.y));
        }
        let mut out = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
        crop.write_with_encoder(enc).expect("JPEG encoding into a Vec");
        out
    }

    async fn run<'a>(
        &'a self,
        instruction: &'a str,
        frames: &'a dyn FrameSource,
        dispatch: &'a Dispatch<'a>,
        should_stop: &'a ShouldStop<'a>,
        stop_after_press: bool,
    ) -> PointResult {
        if instruction.trim().is_empty() {
            return PointResult::new("error", "empty instruction");
        }
        let t_start = Instant::now();
        let Some(frame) = frames.newest() else {
            return PointResult::new("error", "no frame");
        };
        let img = match self.source(&frame) {
            Ok(i) => i,
            Err(e) => return PointResult::new("error", format!("frame guard: {e}")),
        };
        let ws = match self.open().await {
            Ok(ws) => ws,
            Err(e) => return PointResult::new("error", format!("cannot reach dexter-server at {}: {e}", self.url)),
        };
        let (mut tx, mut rx) = ws.split();
        let out = self
            .session(
                &mut tx,
                &mut rx,
                Play {
                    instruction,
                    frames,
                    frame,
                    img,
                    dispatch,
                    should_stop,
                    stop_after_press,
                    t_start,
                },
            )
            .await;
        let _ = tx.close().await;
        out.unwrap_or_else(|f| PointResult::new("error", f.detail()))
    }

    async fn session<'a>(&self, tx: &mut Tx, rx: &mut Rx, p: Play<'a>) -> Result<PointResult, Fail> {
        send(tx, wire::config(&self.package_version)).await?;
        let Message::ServerConfig(cfg) = expect(rx, &["server_config"], OPEN_TIMEOUT).await? else {
            unreachable!()
        };
        if !cfg.image_on_every_capture || cfg.combine != "play_steps" {
            return Err(Fail::Pointer("this dexter-server does not serve a step model".into()));
        }
        let (w, h) = (i64::from(p.frame.width()), i64::from(p.frame.height()));
        let display = Rect { x: 0, y: 0, w, h };
        let wanted = lit_bbox(&p.img).map_or(display, |(x0, y0, x1, y1)| Rect {
            x: i64::from(x0),
            y: i64::from(y0),
            w: i64::from(x1 - x0),
            h: i64::from(y1 - y0),
        });
        send(tx, wire::view(display, wanted)).await?;
        let mut answer = expect(rx, &["view_set", "view_refused"], OPEN_TIMEOUT).await?;
        if matches!(answer, Message::ViewRefused(_)) && wanted != display {
            send(tx, wire::view(display, display)).await?;
            answer = expect(rx, &["view_set", "view_refused"], OPEN_TIMEOUT).await?;
        }
        let capture = match answer {
            Message::ViewSet(r) => r,
            Message::ViewRefused(why) => {
                return Err(Fail::Pointer(format!("dexter-server refused the {w}x{h} frame: {why}")));
            }
            _ => unreachable!(),
        };
        if capture.x < 0 || capture.y < 0 || capture.x + capture.w > w || capture.y + capture.h > h {
            return Err(Fail::Pointer(format!(
                "dexter-server set a view Rect(x={}, y={}, w={}, h={}) outside the {w}x{h} frame",
                capture.x, capture.y, capture.w, capture.h
            )));
        }
        let lane = Lane::new(capture, Some((capture.x + capture.w / 2, capture.y + capture.h / 2)));
        send(tx, wire::warmup(&self.encode(&p.img, capture, lane.cursor))).await?;
        expect(rx, &["warmup_done"], WARMUP_TIMEOUT).await?;
        let mut raw = [0u8; 10];
        getrandom::fill(&mut raw).map_err(|e| Fail::Pointer(e.to_string()))?;
        let sid = format!("ff_{}", raw.iter().map(|b| format!("{b:02x}")).collect::<String>());
        send(tx, wire::session("session_begin", &sid).map_err(Fail::Pointer)?).await?;
        expect(rx, &["session_ready"], OPEN_TIMEOUT).await?;
        let mut result = PointResult::new("timeout", "");
        result.capture = Some(capture);
        result.setup_ms = p.t_start.elapsed().as_secs_f64() * 1000.0;
        let shared = Mutex::new(Shared {
            lane,
            result,
            ..Shared::default()
        });
        let played = self.play(tx, rx, &sid, &cfg, &p, &shared).await;
        let mut sh = shared.into_inner().unwrap_or_else(|e| e.into_inner());
        sh.result.lines = std::mem::take(&mut sh.lane.sent);
        if let Ok(end) = wire::session("session_end", &sid)
            && send(tx, end).await.is_ok()
        {
            let _ = expect(rx, &["session_ended"], Duration::from_secs(2)).await;
        }
        played.map(|()| sh.result)
    }

    async fn play<'a>(
        &self,
        tx: &mut Tx,
        rx: &mut Rx,
        sid: &str,
        cfg: &ServerConfig,
        p: &Play<'a>,
        shared: &Mutex<Shared>,
    ) -> Result<(), Fail> {
        let sh = || lock(shared);
        let hz = cfg.control_hz;
        sh().steps = Steps::new(cfg.request_stride);
        let capture = sh().lane.capture;
        let (cx, cy) = sh().lane.cursor.expect("the lane starts at the capture centre");
        let mut state = [
            (cx - capture.x) as f64 / capture.w as f64,
            (cy - capture.y) as f64 / capture.h as f64,
            0.0,
            0.0,
            0.0,
        ];
        let t0 = Instant::now();
        let frame_now = || (t0.elapsed().as_secs_f64() * hz as f64) as i64;
        let (queue, mut lines) = mpsc::unbounded_channel::<Option<String>>();

        // In order, one at a time: each line waits for the gate and the client.
        let sender = async {
            while let Some(Some(line)) = lines.recv().await {
                if sh().dropped {
                    return;
                }
                if !(p.dispatch)(line.clone()).await {
                    sh().failed.push(line);
                    return;
                }
                let verb = line.split_whitespace().next().unwrap_or_default();
                let mut s = sh();
                if s.result.first_press_ms.is_none() && PRESSES.contains(&verb) {
                    s.result.first_press_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    if p.stop_after_press {
                        s.ending.push("pressed".into());
                        return;
                    }
                }
            }
        };
        let receiver = async {
            loop {
                let a = match recv(rx).await? {
                    Message::Actions(a) => a,
                    Message::ObsAck(..) | Message::Keepalive => continue,
                    other => {
                        return Err(Fail::Pointer(format!("unexpected {} during a session", other.kind())));
                    }
                };
                if a.session_id != sid {
                    return Err(Fail::Pointer("actions for another session".into()));
                }
                let mut s = sh();
                if let Some(sent) = s.requested_at.remove(&a.read_frame_id) {
                    s.result.step_ms.push(sent.elapsed().as_secs_f64() * 1000.0);
                }
                s.result.inference_ms.push(a.inference_ms);
                s.result.steps += 1;
                s.steps.take(&a, frame_now());
                if let Some(st @ ("complete" | "impossible")) = a.step_status.as_deref() {
                    s.ending
                        .push(if st == "complete" { "done" } else { "impossible" }.into());
                    return Ok(());
                }
                let held = s.lane.held();
                let g = classify(
                    &a.rows,
                    held,
                    cfg.button_threshold,
                    cfg.scroll_threshold,
                    cfg.scroll_gain,
                );
                for line in s.lane.lines(g) {
                    let verb = line.split_whitespace().next().unwrap_or_default();
                    if PRESSES.contains(&verb) {
                        if verb == "scroll" {
                            s.used_scrolls += 1;
                        } else {
                            s.used_presses += 1;
                        }
                    }
                    if s.used_presses > self.max_presses || s.used_scrolls > self.max_scrolls {
                        // The screen did not show the effect Dexter wanted, so it
                        // presses again. Never repeat a click without limit.
                        s.result.detail = format!(
                            "press limit ({} clicks, {} scrolls) reached",
                            self.max_presses, self.max_scrolls
                        );
                        s.ending.push("stopped".into());
                        return Ok(());
                    }
                    let _ = queue.send(Some(line));
                }
            }
        };
        let mut sender = pin!(sender);
        let mut receiver = pin!(receiver);
        let mut send_done = false;
        let mut recv_out: Option<Result<(), Fail>> = None;

        send(tx, wire::instruction(sid, p.instruction, 0).map_err(Fail::Pointer)?).await?;
        let mut seq = p.frame.seq;
        let (fw, fh) = (p.frame.width(), p.frame.height());
        let mut img = p.img.clone();
        let mut cached: Option<Encoded> = None;
        let mut last_frame_id = -1i64;
        let outcome: Result<(), Fail> = 'run: loop {
            // Let the sender and receiver run between ticks.
            if !send_done && sender.as_mut().now_or_never().is_some() {
                send_done = true;
            }
            if recv_out.is_none()
                && let Some(r) = receiver.as_mut().now_or_never()
            {
                recv_out = Some(r);
            }
            {
                let mut s = sh();
                if let Some(e) = s.ending.first().cloned() {
                    s.result.status = e;
                    break Ok(());
                }
            }
            if let Some(r) = recv_out.take() {
                if let Err(f) = r {
                    break Err(f);
                }
                let mut s = sh();
                s.result.status = s.ending.first().cloned().unwrap_or_else(|| "error".into());
                break Ok(());
            }
            {
                let mut s = sh();
                if !s.failed.is_empty() || send_done {
                    let first = s.failed.first().cloned().unwrap_or_else(|| "?".into());
                    s.result.status = "stopped".into();
                    s.result.detail = format!("command not run: {first}");
                    break Ok(());
                }
            }
            if (p.should_stop)() {
                let mut s = sh();
                (s.result.status, s.result.detail) = ("stopped".into(), "interrupted".into());
                break Ok(());
            }
            if t0.elapsed().as_secs_f64() > self.max_seconds {
                let mut s = sh();
                s.result.status = "timeout".into();
                s.result.detail = format!("no done after {:.0} s", self.max_seconds);
                break Ok(());
            }
            let fid = frame_now();
            if fid <= last_frame_id {
                let wait = Duration::from_secs_f64(
                    ((last_frame_id + 1) as f64 / hz as f64 - t0.elapsed().as_secs_f64()).max(0.0),
                );
                tokio::select! {
                    () = &mut sender, if !send_done => send_done = true,
                    r = &mut receiver, if recv_out.is_none() => recv_out = Some(r),
                    () = tokio::time::sleep(wait) => {}
                }
                continue;
            }
            last_frame_id = fid;
            if let Some(newest) = p.frames.newest()
                && newest.seq != seq
            {
                if (newest.width(), newest.height()) != (fw, fh) {
                    // The app crop changed (window resized or moved to
                    // another display): pending points are in the old frame.
                    drop_run(&mut sh(), "frame size changed".into());
                    break 'run Ok(());
                }
                match self.source(&newest) {
                    Ok(i) => img = i,
                    Err(e) => {
                        let why: String = e.chars().take(200).collect();
                        drop_run(&mut sh(), format!("frame guard refused a frame mid-run: {why}"));
                        break 'run Ok(());
                    }
                }
                seq = newest.seq;
            }
            let request = {
                let mut s = sh();
                while s.steps.rows.front().is_some_and(|(f, _)| *f <= fid) {
                    let (_, row) = s.steps.rows.pop_front().expect("checked");
                    let b = cfg.button_threshold;
                    state = [
                        row[0],
                        row[1],
                        f64::from(u8::from(row[2] > b)),
                        f64::from(u8::from(row[3] > b)),
                        if row[4].abs() >= cfg.scroll_threshold {
                            row[4]
                        } else {
                            0.0
                        },
                    ];
                }
                let request = s.steps.due(fid);
                if request {
                    s.steps.requested(fid);
                    s.requested_at.insert(fid, Instant::now());
                }
                request
            };
            let key = (seq, to_px(state[0], state[1], capture));
            if cached.as_ref().is_none_or(|(k, _)| *k != key) {
                cached = Some((key, self.encode(&img, capture, Some(key.1))));
            }
            let jpeg = &cached.as_ref().expect("just set").1;
            if let Err(f) = send(tx, wire::obs(sid, jpeg, &state, fid, fid as f64 / hz as f64, request)).await {
                break Err(f);
            }
            state[4] = 0.0; // a scroll is reported once
        };
        // The receiver is no longer polled: no more steps are read.
        let _ = queue.send(None);
        // Let lines already decided finish: they are short and gated.
        if !send_done {
            let _ = tokio::time::timeout(STEP_TIMEOUT, &mut sender).await;
        }
        let mut s = sh();
        if let Some(first) = s.failed.first().cloned()
            && !matches!(s.result.status.as_str(), "stopped" | "error")
        {
            s.result.status = "stopped".into();
            s.result.detail = format!("command not run: {first}");
        }
        outcome
    }

    /// One config handshake, no frames. A plain status line.
    pub async fn probe(&self, timeout: Duration) -> Result<String, String> {
        let t0 = Instant::now();
        let ws = match tokio::time::timeout(timeout, self.open()).await {
            Ok(Ok(ws)) => ws,
            Ok(Err(e)) => return Err(format!("cannot reach {} ({e})", self.url)),
            Err(_) => return Err(format!("cannot reach {} (TimeoutError)", self.url)),
        };
        let (mut tx, mut rx) = ws.split();
        let answer = async {
            send(&mut tx, wire::config(&self.package_version)).await?;
            expect(&mut rx, &["server_config"], timeout).await
        }
        .await;
        let _ = tx.close().await;
        match answer {
            Ok(Message::ServerConfig(cfg)) => Ok(format!(
                "model {}, {} Hz, handshake {:.0} ms",
                cfg.model.as_deref().unwrap_or("unnamed"),
                cfg.control_hz,
                t0.elapsed().as_secs_f64() * 1000.0
            )),
            Ok(_) => unreachable!(),
            Err(f) => {
                let d: String = f.detail().chars().take(120).collect();
                Err(format!("{} answered but not as a dexter-server ({d})", self.url))
            }
        }
    }
}

/// End with an error and send none of the lines still queued.
fn drop_run(s: &mut Shared, reason: String) {
    s.dropped = true;
    s.result.status = "error".into();
    s.result.detail = reason;
}

struct Play<'a> {
    instruction: &'a str,
    frames: &'a dyn FrameSource,
    frame: Arc<ScreenFrame>,
    img: RgbImage,
    dispatch: &'a Dispatch<'a>,
    should_stop: &'a ShouldStop<'a>,
    stop_after_press: bool,
    t_start: Instant,
}

#[derive(Default)]
struct Shared {
    lane: Lane,
    steps: Steps,
    result: PointResult,
    ending: Vec<String>,
    failed: Vec<String>,
    dropped: bool,
    used_presses: u32,
    used_scrolls: u32,
    requested_at: HashMap<i64, Instant>,
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Pointer for DexterPointer {
    fn name(&self) -> &str {
        "dexter"
    }

    fn point<'a>(
        &'a self,
        instruction: &'a str,
        frames: &'a dyn FrameSource,
        dispatch: &'a Dispatch<'a>,
        should_stop: &'a ShouldStop<'a>,
        stop_after_press: bool,
    ) -> PointFuture<'a> {
        Box::pin(self.run(instruction, frames, dispatch, should_stop, stop_after_press))
    }
}
