//! Gemini Computer Use (providers/gemini_computer_use.py):
//! `streamGenerateContent` with the native `computerUse` tool for
//! `ENVIRONMENT_DESKTOP`. The model answers with actions on a 0-999 grid;
//! each becomes Freefall command lines in screenshot pixels as it arrives.
//!
//! Unknown or unsupported actions, and blocked or unconfirmed safety
//! decisions, become `say "..."` lines: nothing is dropped silently. Used as
//! a planner and as Live's grounder (the default `grounder`).

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::adapters::gemini::default_thinking;
use crate::http::{SseItem, sse_post};
use crate::keys::{KeyHost, normalize_key};
use crate::{CoordinateSpace, EventStream, Provider, ProviderError, Request, Role, StreamEvent, WireFormat};

pub const DEFAULT_MODEL: &str = "gemini-4-neon";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_ENVIRONMENT: &str = "ENVIRONMENT_DESKTOP";
const GRID_SIZE: f64 = 1000.0;
const DEFAULT_SCROLL_MAGNITUDE: i64 = 300;
/// commands.py limits (rustfall_brain::commands has the same).
const MAX_TYPE_CHARS: usize = 2_000;
const MAX_WAIT_MS: i64 = 10_000;

/// X11 / Playwright / W3C names Gemini uses -> canonical key names.
const KEY_ALIASES: &[(&str, &str)] = &[
    ("control_l", "control"),
    ("control_r", "rightcontrol"),
    ("ctrl_l", "control"),
    ("ctrl_r", "rightcontrol"),
    ("shift_l", "shift"),
    ("shift_r", "rightshift"),
    ("alt_l", "option"),
    ("alt_r", "rightoption"),
    ("option_l", "option"),
    ("option_r", "rightoption"),
    ("super_l", "cmd"),
    ("super_r", "rightcmd"),
    ("meta_l", "cmd"),
    ("meta_r", "rightcmd"),
    ("command_l", "cmd"),
    ("command_r", "rightcmd"),
    ("caps_lock", "capslock"),
    ("arrow_left", "left"),
    ("arrow_right", "right"),
    ("arrow_up", "up"),
    ("arrow_down", "down"),
    ("kp_enter", "return"),
    ("linefeed", "return"),
    ("prior", "pageup"),
    ("next", "pagedown"),
    ("bracketleft", "["),
    ("bracketright", "]"),
    ("apostrophe", "'"),
    ("grave", "`"),
    ("audio_raise_volume", "volumeup"),
    ("audio_lower_volume", "volumedown"),
    ("audio_mute", "mute"),
];

// ------------------------------------------------------------ Python values

fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn repr_str(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Python `repr()` of a float.
fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if f == f.trunc() && f.abs() < 1e16 {
        return format!("{f:.1}");
    }
    let s = format!("{f:?}");
    // Rust "1e20" vs Python "1e+20".
    match s.split_once('e') {
        Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
        _ => s,
    }
}

fn number_repr(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        float_repr(n.as_f64().unwrap_or(0.0))
    }
}

/// Python `repr()` of a JSON value as `json.loads` gives it.
fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => number_repr(n),
        Value::String(s) => repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python `str()` of a JSON value.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

// ------------------------------------------------------------ lines

/// Text as one double-quoted argument for the command grammar.
pub fn quote_arg(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

pub fn format_say(text: &str) -> String {
    let cleaned = text
        .split(py_space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "say {}",
        quote_arg(if cleaned.is_empty() { "action noted" } else { &cleaned })
    )
}

/// A 0-999 grid coordinate -> `[0, size - 1]` screenshot pixels.
pub fn denormalize_coord(value: &Value, size: u32) -> Result<i64, String> {
    let Some(f) = number(value).filter(|f| f.is_finite()) else {
        return Err(format!("invalid coordinate: {}", py_repr(value)));
    };
    let clamped = f.clamp(0.0, GRID_SIZE - 1.0);
    let px = ((clamped / GRID_SIZE) * f64::from(size)) as i64;
    Ok(px.clamp(0, i64::from(size) - 1))
}

/// A 0-999 scroll magnitude -> positive screenshot pixels.
pub fn denormalize_magnitude(value: &Value, axis: u32) -> Result<i64, String> {
    let Some(f) = number(value).filter(|f| f.is_finite()) else {
        return Err(format!("invalid scroll magnitude: {}", py_repr(value)));
    };
    let clamped = f.abs().clamp(0.0, GRID_SIZE);
    Ok(((clamped / GRID_SIZE) * f64::from(axis)).round_ties_even().max(1.0) as i64)
}

/// A Gemini key name -> canonical key name, or None.
pub fn normalize_gemini_key(raw: &str, host: KeyHost) -> Option<String> {
    if raw == " " {
        return Some("space".into());
    }
    let token = py_strip(raw).to_lowercase();
    if token.is_empty() {
        return None;
    }
    if token == "delete" {
        // X11 / Playwright `Delete` is forward delete; macOS Backspace is `BackSpace`.
        return Some("forwarddelete".into());
    }
    let token = KEY_ALIASES
        .iter()
        .find(|(a, _)| *a == token)
        .map_or(token.clone(), |(_, c)| c.to_string());
    let key = normalize_key(&token, host)?;
    // The command line is normalized again by the parser.
    Some(if host.windows && key == "delete" {
        "backspace".into()
    } else {
        key
    })
}

fn extract_xy(data: &Map<String, Value>, w: u32, h: u32, xk: &str, yk: &str) -> Option<(i64, i64)> {
    let (x, y) = (data.get(xk)?, data.get(yk)?);
    Some((denormalize_coord(x, w).ok()?, denormalize_coord(y, h).ok()?))
}

fn unsupported(name: &str, data: &Map<String, Value>, detail: &str) -> String {
    let mut bits = vec![format!("Unsupported Gemini action {name}")];
    if !detail.is_empty() {
        bits.push(detail.to_string());
    }
    if let Some(Value::String(intent)) = data.get("intent")
        && !py_strip(intent).is_empty()
    {
        bits.push(format!("intent: {}", py_strip(intent)));
    }
    format_say(&bits.join("; "))
}

fn key_arg(data: &Map<String, Value>, host: KeyHost) -> Result<String, String> {
    let raw = data.get("key").cloned().unwrap_or(Value::Null);
    match &raw {
        Value::String(s) => normalize_gemini_key(s, host),
        _ => None,
    }
    .ok_or_else(|| format!("unknown key {}", py_repr(&raw)))
}

/// One Gemini Computer Use function call -> Freefall command lines.
pub fn action_to_lines(
    name: &str,
    args: &Value,
    width: u32,
    height: u32,
    require_confirmation_blocks: bool,
    host: KeyHost,
) -> Vec<String> {
    let action = py_strip(name).to_lowercase();
    let empty = Map::new();
    let data = args.as_object().unwrap_or(&empty);
    let xy = |xk: &str, yk: &str| extract_xy(data, width, height, xk, yk);
    let at = |what: &str, pt: Option<(i64, i64)>, f: &dyn Fn(i64, i64) -> String| match pt {
        Some((x, y)) => vec![f(x, y)],
        None => vec![unsupported(&action, data, what)],
    };

    if let Some(Value::Object(safety)) = data.get("safety_decision") {
        let decision = py_strip(&py_str(safety.get("decision").unwrap_or(&json!("")))).to_lowercase();
        let explanation = match safety.get("explanation") {
            Some(v) if truthy(v) => py_strip(&py_str(v)).to_string(),
            _ => String::new(),
        };
        let with = |head: String| {
            if explanation.is_empty() {
                head
            } else {
                format!("{head}: {explanation}")
            }
        };
        if decision == "blocked" {
            return vec![format_say(&with(format!("Blocked action {action}")))];
        }
        if decision == "require_confirmation" && require_confirmation_blocks {
            return vec![format_say(&with(format!("Confirmation required for {action}")))];
        }
    }

    let bad_xy = "missing or invalid x/y";
    match action.as_str() {
        "click" | "click_at" => return at(bad_xy, xy("x", "y"), &|x, y| format!("click {x} {y}")),
        "double_click" => return at(bad_xy, xy("x", "y"), &|x, y| format!("double {x} {y}")),
        "triple_click" => return at(bad_xy, xy("x", "y"), &|x, y| format!("click {x} {y} left x3")),
        "right_click" => return at(bad_xy, xy("x", "y"), &|x, y| format!("click {x} {y} right")),
        "middle_click" => return at(bad_xy, xy("x", "y"), &|x, y| format!("click {x} {y} middle")),
        "move" | "hover_at" => return at(bad_xy, xy("x", "y"), &|x, y| format!("move {x} {y}")),
        "drag_and_drop" => {
            let start = xy("start_x", "start_y").or_else(|| xy("x", "y"));
            let end = xy("end_x", "end_y").or_else(|| xy("destination_x", "destination_y"));
            return match (start, end) {
                (Some(s), Some(e)) => vec![format!("drag {} {} {} {}", s.0, s.1, e.0, e.1)],
                _ => vec![unsupported(&action, data, "missing or invalid drag coordinates")],
            };
        }
        "scroll" | "scroll_at" | "scroll_document" => {
            let center = || {
                (
                    denormalize_coord(&json!(500), width).unwrap_or(0),
                    denormalize_coord(&json!(500), height).unwrap_or(0),
                )
            };
            let pt = if action == "scroll_document" && !data.contains_key("x") && !data.contains_key("y") {
                center()
            } else {
                xy("x", "y").unwrap_or_else(center)
            };
            let direction = py_strip(&py_str(data.get("direction").unwrap_or(&json!("down")))).to_lowercase();
            let default = json!(DEFAULT_SCROLL_MAGNITUDE);
            let mag = data
                .get("magnitude_in_pixels")
                .or_else(|| data.get("magnitude"))
                .unwrap_or(&default);
            let d = match direction.as_str() {
                "down" => denormalize_magnitude(mag, height).map(|m| (0, m)),
                "up" => denormalize_magnitude(mag, height).map(|m| (0, -m)),
                "right" => denormalize_magnitude(mag, width).map(|m| (m, 0)),
                "left" => denormalize_magnitude(mag, width).map(|m| (-m, 0)),
                _ => {
                    return vec![unsupported(
                        &action,
                        data,
                        &format!("unknown scroll direction {}", repr_str(&direction)),
                    )];
                }
            };
            return match d {
                Ok((dx, dy)) => vec![format!("scroll {} {} {dx} {dy}", pt.0, pt.1)],
                Err(e) => vec![unsupported(&action, data, &e)],
            };
        }
        "type" | "type_text_at" => {
            let mut lines = Vec::new();
            if data.contains_key("x") && data.contains_key("y") {
                match xy("x", "y") {
                    Some((x, y)) => lines.push(format!("click {x} {y}")),
                    None => return vec![unsupported(&action, data, "invalid x/y for type")],
                }
            }
            if data.get("clear_before_typing").is_some_and(truthy) {
                lines.push(if host.windows { "press ctrl+a" } else { "press cmd+a" }.to_string());
                lines.push("press delete".into());
            }
            if let Some(Value::String(text)) = data.get("text") {
                let chars: Vec<char> = text.chars().collect();
                for chunk in chars.chunks(MAX_TYPE_CHARS) {
                    lines.push(format!("type {}", quote_arg(&chunk.iter().collect::<String>())));
                }
            }
            if data.get("press_enter").is_some_and(truthy) {
                lines.push("press return".into());
            }
            if lines.is_empty() {
                return vec![unsupported(&action, data, "empty type text")];
            }
            return lines;
        }
        "press_key" | "key_down" | "key_up" => {
            let verb = match action.as_str() {
                "press_key" => "press",
                "key_down" => "hold",
                _ => "release",
            };
            return match key_arg(data, host) {
                Ok(k) => vec![format!("{verb} {k}")],
                Err(e) => vec![unsupported(&action, data, &e)],
            };
        }
        "hotkey" | "key_combination" => {
            let raw = data.get("keys").cloned().unwrap_or(Value::Null);
            let parts: Vec<String> = match &raw {
                Value::String(s) => s.split('+').filter(|p| !p.is_empty()).map(str::to_string).collect(),
                Value::Array(a) => a.iter().map(py_str).collect(),
                _ => vec![],
            };
            if parts.is_empty() {
                return vec![unsupported(&action, data, "missing keys")];
            }
            let mut keys = Vec::new();
            for p in &parts {
                match normalize_gemini_key(p, host) {
                    Some(k) => keys.push(k),
                    None => {
                        let detail = format!("unknown key {} in {}", repr_str(p), py_repr(&raw));
                        return vec![unsupported(&action, data, &detail)];
                    }
                }
            }
            return vec![format!("press {}", keys.join("+"))];
        }
        "wait" | "wait_5_seconds" => {
            let raw = if action == "wait_5_seconds" {
                json!(5)
            } else {
                data.get("seconds").cloned().unwrap_or(json!(1))
            };
            let Some(sec) = number(&raw).filter(|f| f.is_finite()) else {
                return vec![unsupported(
                    &action,
                    data,
                    &format!("invalid seconds {}", py_repr(&raw)),
                )];
            };
            let ms = ((sec * 1000.0).round_ties_even() as i64).clamp(0, MAX_WAIT_MS);
            return vec![format!("wait {ms}")];
        }
        "mouse_down" | "mouse_up" => {
            let button = py_strip(&py_str(data.get("button").unwrap_or(&json!("left")))).to_lowercase();
            let button = if ["left", "right", "middle"].contains(&button.as_str()) {
                button
            } else {
                "left".into()
            };
            let mut lines = Vec::new();
            if data.contains_key("x") || data.contains_key("y") {
                match xy("x", "y") {
                    Some((x, y)) => lines.push(format!("move {x} {y}")),
                    None => return vec![unsupported(&action, data, "invalid x/y")],
                }
            }
            lines.push(if action == "mouse_down" {
                format!("hold mouse {button}")
            } else {
                "release mouse".into()
            });
            return lines;
        }
        _ => {}
    }
    // Known actions without a command, and any unknown one: a say line.
    let mut detail = String::new();
    match action.as_str() {
        "long_press" => {
            if let Some((x, y)) = xy("x", "y") {
                detail = format!("at ({x}, {y})");
            }
        }
        "navigate" => {
            if let Some(Value::String(u)) = data.get("url") {
                detail = format!("url={u}");
            }
        }
        "open_app" => {
            if let Some(Value::String(a)) = data.get("app_name") {
                detail = format!("app={a}");
            }
        }
        _ => {}
    }
    let shown = if action.is_empty() { "unknown" } else { &action };
    vec![unsupported(shown, data, &detail)]
}

// ------------------------------------------------------------ request

/// The `streamGenerateContent` body with the `computerUse` tool.
pub fn build_payload(req: &Request, environment: &str, thinking_level: Option<&str>) -> Value {
    let system: Vec<&str> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System && !m.content.is_empty())
        .map(|m| m.content.as_str())
        .collect();
    let mut contents: Vec<Value> = req
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .map(|m| {
            let role = if m.role == Role::Assistant { "model" } else { "user" };
            json!({"role": role, "parts": [{"text": m.content}]})
        })
        .collect();
    if !req.images.is_empty() {
        if contents.last().is_none_or(|c| c["role"] != "user") {
            contents.push(json!({"role": "user", "parts": []}));
        }
        let last = contents.last_mut().expect("a user turn");
        let mut parts: Vec<Value> = req
            .images
            .iter()
            .map(|f| json!({"inlineData": {"mimeType": f.mime(), "data": f.b64()}}))
            .collect();
        parts.extend(last["parts"].as_array().cloned().unwrap_or_default());
        last["parts"] = Value::Array(parts);
    }
    if contents.is_empty() {
        contents.push(json!({"role": "user", "parts": [{"text": "Inspect the screen and choose the next action."}]}));
    }
    let mut gen_cfg = json!({"maxOutputTokens": req.max_tokens});
    if let Some(level) = thinking_level.filter(|l| !l.is_empty()) {
        gen_cfg["thinkingConfig"] = json!({"thinkingLevel": level});
    }
    let mut payload = json!({
        "contents": contents,
        "tools": [{"computerUse": {"environment": environment}}],
        "generationConfig": gen_cfg,
    });
    if !system.is_empty() {
        payload["systemInstruction"] = json!({"parts": [{"text": system.join("\n\n")}]});
    }
    payload
}

/// Drives a Gemini Computer Use model and streams command lines.
pub struct ComputerUseProvider {
    pub name: String,
    pub model: String,
    pub key: Option<String>,
    pub base_url: String,
    pub environment: String,
    pub default_size: (u32, u32),
    pub thinking_level: Option<String>,
    pub require_confirmation_blocks: bool,
    pub host: KeyHost,
}

impl ComputerUseProvider {
    pub fn new(model: &str, key: Option<String>, base_url: &str) -> Self {
        let model = if model.is_empty() { DEFAULT_MODEL } else { model };
        let model = model.strip_prefix("models/").unwrap_or(model).to_string();
        let base_url = if base_url.is_empty() {
            DEFAULT_BASE_URL
        } else {
            base_url
        };
        let thinking_level =
            default_thinking(&model).and_then(|t| t.get("thinkingLevel").and_then(Value::as_str).map(str::to_string));
        ComputerUseProvider {
            name: format!("gemini-computer-use:{model}"),
            model,
            key: key.filter(|k| !k.is_empty()),
            base_url: base_url.trim_end_matches('/').to_string(),
            environment: DEFAULT_ENVIRONMENT.into(),
            default_size: (1280, 800),
            thinking_level,
            require_confirmation_blocks: true,
            host: KeyHost::local(),
        }
    }
}

/// The buffered text parts as one say line.
fn flush(buf: &mut String) -> Option<String> {
    let text = std::mem::take(buf);
    let text = py_strip(&text);
    (!text.is_empty()).then(|| format_say(text) + "\n")
}

/// What one SSE event of a computer-use reply yields, in order.
pub fn event_lines(
    ev: &Map<String, Value>,
    buf: &mut String,
    size: (u32, u32),
    require_confirmation_blocks: bool,
    host: KeyHost,
) -> Result<Vec<StreamEvent>, ProviderError> {
    if let Some(err) = ev.get("error") {
        let status = [err.get("status"), err.get("code")]
            .into_iter()
            .flatten()
            .find(|v| truthy(v))
            .map_or("unknown".to_string(), py_str);
        return Err(ProviderError::Failed(format!("Gemini Computer Use error: {status}")));
    }
    let mut out = Vec::new();
    if let Some(Value::Object(u)) = ev.get("usageMetadata") {
        let n = |k: &str| u.get(k).and_then(Value::as_u64);
        out.push(StreamEvent::Usage {
            input: n("promptTokenCount"),
            output: n("candidatesTokenCount"),
        });
    }
    for cand in ev.get("candidates").and_then(Value::as_array).into_iter().flatten() {
        for part in cand
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if part.get("thought").is_some_and(truthy) {
                continue;
            }
            let fc = [part.get("functionCall"), part.get("function_call")]
                .into_iter()
                .flatten()
                .find(|v| truthy(v));
            if let Some(Value::Object(fc)) = fc {
                if let Some(line) = flush(buf) {
                    out.push(StreamEvent::Text(line));
                }
                let name = py_str(fc.get("name").unwrap_or(&json!("")));
                let lines = action_to_lines(
                    &name,
                    fc.get("args").unwrap_or(&Value::Null),
                    size.0,
                    size.1,
                    require_confirmation_blocks,
                    host,
                );
                out.extend(lines.into_iter().map(|l| StreamEvent::Text(l + "\n")));
                continue;
            }
            if let Some(Value::String(text)) = part.get("text")
                && !text.is_empty()
            {
                buf.push_str(text);
                if text.contains('\n')
                    && let Some(line) = flush(buf)
                {
                    out.push(StreamEvent::Text(line));
                }
            }
        }
    }
    Ok(out)
}

impl Provider for ComputerUseProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn format(&self) -> Option<WireFormat> {
        Some(WireFormat::Gemini)
    }
    fn base_url(&self) -> &str {
        &self.base_url
    }
    fn supports_images(&self) -> bool {
        true
    }
    /// The grid is turned into pixels here, before the lines go out.
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }

    fn stream(&self, req: Request) -> EventStream {
        let Some(key) = self.key.clone() else {
            let err = ProviderError::Failed("no Gemini API key (set GEMINI_API_KEY)".into());
            return Box::pin(futures_util::stream::once(async move { Err(err) }));
        };
        let size = req.images.last().map_or(self.default_size, |f| (f.width, f.height));
        let url = format!("{}/models/{}:streamGenerateContent?alt=sse", self.base_url, self.model);
        let headers = vec![
            ("x-goog-api-key".to_string(), key.clone()),
            ("content-type".to_string(), "application/json".to_string()),
        ];
        let (environment, confirm, host) = (self.environment.clone(), self.require_confirmation_blocks, self.host);
        let mut thinking = self.thinking_level.clone();
        Box::pin(async_stream::try_stream! {
            loop {
                let payload = build_payload(&req, &environment, thinking.as_deref());
                let mut s = std::pin::pin!(sse_post(url.clone(), headers.clone(), payload, vec![key.clone()]));
                let mut buf = String::new();
                let mut yielded = false;
                let mut retry = false;
                while let Some(item) = s.next().await {
                    let ev = match item {
                        Ok(SseItem::Headers) => {
                            yield StreamEvent::Headers;
                            continue;
                        }
                        Ok(SseItem::Json(ev)) => ev,
                        // Some models reject a thinkingLevel with HTTP 400: drop it once.
                        Err(e) if thinking.is_some() && !yielded && e.to_string().contains("HTTP 400") => {
                            retry = true;
                            break;
                        }
                        Err(e) => Err(e)?,
                    };
                    for out in event_lines(&ev, &mut buf, size, confirm, host)? {
                        yielded |= matches!(out, StreamEvent::Text(_));
                        yield out;
                    }
                }
                if retry {
                    thinking = None;
                    continue;
                }
                if let Some(line) = flush(&mut buf) {
                    yield StreamEvent::Text(line);
                }
                return;
            }
        })
    }
}
