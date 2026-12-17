//! Live model catalogs (OpenRouter, Vercel AI Gateway) filtered to models
//! that can drive Freefall: they take images and call tools (`catalog.py`).
//!
//! The request is a plain GET of the public model list: no key, no cookie,
//! no prompt, no screen, to `base_url(vendor) + "/models"`, with a client of
//! its own. The result is cached in `data_dir/catalog/<vendor>.json` with
//! its fetch time for 24 hours; when the network fails, the cache is used
//! whatever its age, and its date is shown.
//!
//! `tested_models.json` (next to the Python brain's catalog.py) lists the
//! models that passed the Freefall benchmark; they are marked "tested".
//!
//! Unlike Python (which ignores proxy settings here), the request goes
//! through the system proxy when one is set, like every other Rustfall
//! request; it still carries no credentials.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rustfall_config::i18n::Lang;
use rustfall_config::{Config, Env};
use serde_json::{Map, Value, json};

pub const VENDORS: &[&str] = &["openrouter", "vercel"];
pub const TTL_S: f64 = 24.0 * 3600.0;
pub const USER_AGENT: &str = "freefall-catalog/1";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const TESTED: &str = include_str!("../../../../src/freefall/tested_models.json");

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub vision: bool,
    pub tools: bool,
    pub context: i64,
    pub tested: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    pub vendor: String,
    pub models: Vec<Model>,
    /// Epoch seconds.
    pub fetched_at: f64,
    /// network, cache or stale cache, plus any fetch or write failure.
    pub source: String,
}

impl Catalog {
    /// "2025-12-06 05:46 UTC".
    pub fn date(&self) -> String {
        utc_minute(self.fetched_at)
    }

    pub fn filtered(&self, vision: bool, tools: bool) -> Vec<&Model> {
        self.models
            .iter()
            .filter(|m| (m.vision || !vision) && (m.tools || !tools))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogError(pub String);

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CatalogError {}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `datetime.fromtimestamp(t, utc).strftime("%Y-%m-%d %H:%M UTC")`.
pub fn utc_minute(t: f64) -> String {
    let secs = t.floor() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

// ------------------------------------------------------------ Python values

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `x or default`.
fn or<'a>(v: Option<&'a Value>, default: &'a Value) -> &'a Value {
    v.filter(|v| truthy(v)).unwrap_or(default)
}

/// Python's `needle in value`: a list item, a substring or a dict key.
/// None where Python raises (a number or None).
fn contains(value: &Value, needle: &str) -> Option<bool> {
    match value {
        Value::Array(a) => Some(a.iter().any(|x| x.as_str() == Some(needle))),
        Value::String(s) => Some(s.contains(needle)),
        Value::Object(o) => Some(o.contains_key(needle)),
        _ => None,
    }
}

/// Python's `str(value)` for a model id or name.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Null => "None".into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if !n.is_i64() && !n.is_u64() && f.fract() == 0.0 && f.abs() < 1e16 => format!("{f:.1}"),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

/// Python's whitespace, as `str.strip` sees it.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python's `int(value)`; None where it raises.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::String(s) => {
            let t = s.trim_matches(py_space);
            let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
            let ok = !digits.is_empty()
                && !digits.starts_with('_')
                && !digits.ends_with('_')
                && !digits.contains("__")
                && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
            if !ok {
                return None;
            }
            t.replace('_', "").parse().ok()
        }
        _ => None,
    }
}

/// Python's `float(value)`; None where it raises.
fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim_matches(py_space).replace('_', "");
            match t.to_ascii_lowercase().trim_start_matches(['+', '-']) {
                "inf" | "infinity" | "nan" => None, // a date from it fails in Python too
                _ => t.parse().ok(),
            }
        }
        _ => None,
    }
}

// ----------------------------------------------------------------- parsing

fn openrouter(entry: &Map<String, Value>) -> Option<Option<Model>> {
    let empty = json!({});
    let arch = or(entry.get("architecture"), &empty).as_object()?;
    let none = json!([]);
    let text = json!(["text"]);
    let inputs = or(arch.get("input_modalities"), &none);
    let outputs = or(arch.get("output_modalities"), &text);
    if !contains(outputs, "text")? {
        return Some(None);
    }
    let params = or(entry.get("supported_parameters"), &none);
    let id = py_str(&entry["id"]);
    Some(Some(Model {
        name: py_str(or(entry.get("name"), &entry["id"])),
        vision: contains(inputs, "image")?,
        tools: contains(params, "tools")?,
        context: py_int(or(entry.get("context_length"), &json!(0)))?,
        tested: false,
        id,
    }))
}

fn vercel(entry: &Map<String, Value>) -> Option<Option<Model>> {
    let language = json!("language");
    if entry.get("type").unwrap_or(&language) != &language {
        return Some(None);
    }
    let (none, empty, text) = (json!([]), json!({}), json!(["text"]));
    let tags = or(entry.get("tags"), &none);
    let mods = or(entry.get("modalities"), &empty).as_object()?;
    if !contains(or(mods.get("output"), &text), "text")? {
        return Some(None);
    }
    let vision = contains(tags, "vision")? || contains(or(mods.get("input"), &none), "image")?;
    let tools = contains(tags, "tool-use")? || contains(or(entry.get("supported_parameters"), &none), "tools")?;
    Some(Some(Model {
        id: py_str(&entry["id"]),
        name: py_str(or(entry.get("name"), &entry["id"])),
        vision,
        tools,
        context: py_int(or(entry.get("context_window"), &json!(0)))?,
        tested: false,
    }))
}

/// The models in a catalog answer, sorted by id. Entries Python would skip
/// (no id, a bad number) are skipped; so are malformed ones it would choke on.
pub fn parse(vendor: &str, body: &Value) -> Result<Vec<Model>, CatalogError> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Err(CatalogError(format!("{vendor} catalog: no model list in the answer")));
    };
    let mut out: Vec<Model> = data
        .iter()
        .filter_map(Value::as_object)
        .filter(|e| e.get("id").is_some_and(truthy))
        .filter_map(|e| match vendor {
            "vercel" => vercel(e),
            _ => openrouter(e),
        })
        .flatten()
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

// ------------------------------------------------------------------ tested

/// The ids marked tested for `vendor`, from `text` (tested_models.json).
pub fn tested_ids(vendor: &str, text: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    v.get("models")
        .and_then(|m| m.get(vendor))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The tested list shipped with Freefall.
pub fn builtin_tested() -> &'static str {
    TESTED
}

// ------------------------------------------------------------------- cache

pub fn cache_path(data_dir: &Path, vendor: &str) -> PathBuf {
    data_dir.join("catalog").join(format!("{vendor}.json"))
}

fn valid_row(row: &Value) -> bool {
    let Some(r) = row.as_object() else { return false };
    r.get("id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim_matches(py_space).is_empty())
        && r.get("name").is_some_and(Value::is_string)
        && r.get("vision").is_some_and(Value::is_boolean)
        && r.get("tools").is_some_and(Value::is_boolean)
        && r.get("context").and_then(Value::as_i64).is_some_and(|c| c >= 0)
        && r.get("context").is_some_and(|c| c.is_i64() || c.is_u64())
}

/// The cached (fetch time, models), or None when the file is missing or
/// anything in it is not what a cache holds.
pub fn read_cache(path: &Path) -> Option<(f64, Vec<Model>)> {
    let data: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let rows = data.get("models")?.as_array()?;
    if !rows.iter().all(valid_row) {
        return None;
    }
    let models = rows
        .iter()
        .map(|r| Model {
            id: r["id"].as_str().unwrap().to_string(),
            name: r["name"].as_str().unwrap().to_string(),
            vision: r["vision"].as_bool().unwrap(),
            tools: r["tools"].as_bool().unwrap(),
            context: r["context"].as_i64().unwrap(),
            tested: false,
        })
        .collect();
    Some((py_float(data.get("fetched_at")?)?, models))
}

fn write_cache(path: &Path, fetched_at: f64, models: &[Model]) -> std::io::Result<()> {
    let dir = path.parent().expect("a cache file has a folder");
    std::fs::create_dir_all(dir)?;
    let rows: Vec<Value> = models
        .iter()
        .map(|m| json!({"id": m.id, "name": m.name, "vision": m.vision, "tools": m.tools, "context": m.context}))
        .collect();
    let text = serde_json::to_string(&json!({"fetched_at": fetched_at, "models": rows})).expect("JSON");
    // Concurrent refreshes write separate files; the rename publishes a whole one.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut tmp, text.as_bytes())?;
    let tmp = tmp.into_temp_path();
    let mut last = None;
    for delay in [1u64, 4, 16, 32, 0] {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            // Windows: another refresh may briefly hold the file open.
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && delay > 0 => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(delay));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.expect("an error"))
}

// ------------------------------------------------------------------- fetch

/// Python's `repr()` of a plain string (vendor names: printable ASCII).
fn simple_repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{}\"", s.replace('\\', "\\\\"))
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

pub fn catalog_url(vendor: &str, cfg: &Config, env: &dyn Env) -> Result<String, CatalogError> {
    if !VENDORS.contains(&vendor) {
        return Err(CatalogError(format!(
            "no public catalog for {}; pick one of: {}",
            simple_repr(vendor),
            VENDORS.join(", ")
        )));
    }
    let base = cfg.base_url(vendor, env).map_err(|e| CatalogError(e.to_string()))?;
    Ok(format!("{base}/models"))
}

/// httpx's exception class name for a failed request.
fn error_name(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() && e.is_connect() {
        "ConnectTimeout"
    } else if e.is_timeout() {
        "ReadTimeout"
    } else if e.is_connect() {
        "ConnectError"
    } else if e.is_body() || e.is_decode() {
        "ReadError"
    } else {
        "TransportError"
    }
}

/// GET the public model list with only user-agent and accept headers.
pub async fn fetch(url: &str) -> Result<Value, CatalogError> {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| CatalogError(error_name(&e).into()))?;
    let net = |e: reqwest::Error| CatalogError(error_name(&e).into());
    let mut resp = client
        .get(url)
        .header("user-agent", USER_AGENT)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(net)?;
    let status = resp.status().as_u16();
    if status >= 400 {
        return Err(CatalogError(format!("HTTP {status} from {host}")));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(net)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BYTES {
            return Err(CatalogError(format!(
                "catalog from {host} is larger than {} MB",
                MAX_BYTES / (1 << 20)
            )));
        }
    }
    serde_json::from_slice(&body).map_err(|_| CatalogError(format!("catalog from {host} is not JSON")))
}

/// The catalog for `vendor`: from the cache when under 24 h old (unless
/// `refresh`), else from the network, else the stale cache with its date.
pub async fn load(
    vendor: &str,
    cfg: &Config,
    env: &dyn Env,
    refresh: bool,
    now: f64,
    tested: &str,
) -> Result<Catalog, CatalogError> {
    let url = catalog_url(vendor, cfg, env)?;
    let path = cache_path(&cfg.data_path(env), vendor);
    let cached = read_cache(&path);
    let fresh = cached
        .as_ref()
        .filter(|(at, _)| !refresh && (0.0..TTL_S).contains(&(now - at)));
    let mut cat = match fresh {
        Some((at, models)) => Catalog {
            vendor: vendor.into(),
            models: models.clone(),
            fetched_at: *at,
            source: "cache".into(),
        },
        None => match fetch(&url).await.and_then(|body| parse(vendor, &body)) {
            Ok(models) => {
                let source = match write_cache(&path, now, &models) {
                    Ok(()) => "network",
                    Err(_) => "network (cache write failed)",
                };
                Catalog {
                    vendor: vendor.into(),
                    models,
                    fetched_at: now,
                    source: source.into(),
                }
            }
            Err(CatalogError(reason)) => match cached {
                Some((at, models)) => Catalog {
                    vendor: vendor.into(),
                    models,
                    fetched_at: at,
                    source: format!("stale cache (network failed: {reason})"),
                },
                None => {
                    return Err(CatalogError(format!(
                        "could not fetch the {vendor} catalog ({reason}) and there is no cached copy"
                    )));
                }
            },
        },
    };
    let ids = tested_ids(vendor, tested);
    for m in &mut cat.models {
        m.tested = ids.contains(&m.id);
    }
    Ok(cat)
}

/// The shape the app reads (`freefall models --json`).
pub fn to_json(cat: &Catalog, models: &[&Model]) -> Value {
    json!({
        "vendor": cat.vendor,
        "fetched_at": cat.date(),
        "source": cat.source,
        "models": models
            .iter()
            .map(|m| json!({
                "id": m.id, "name": m.name, "vision": m.vision, "tools": m.tools,
                "context": m.context, "tested": m.tested,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Python's `json.dumps(v, indent=1)`: one space per level, non-ASCII as
/// \uXXXX escapes.
pub fn dumps_indent1(v: &Value) -> String {
    fn string(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                c if (c as u32) < 0x20 || (c as u32) > 0x7f => {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
    fn go(v: &Value, depth: usize, out: &mut String) {
        let pad = |d: usize, out: &mut String| {
            out.push('\n');
            out.push_str(&" ".repeat(d));
        };
        match v {
            Value::Array(a) if !a.is_empty() => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    pad(depth + 1, out);
                    go(x, depth + 1, out);
                }
                pad(depth, out);
                out.push(']');
            }
            Value::Object(o) if !o.is_empty() => {
                out.push('{');
                for (i, (k, x)) in o.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    pad(depth + 1, out);
                    string(k, out);
                    out.push_str(": ");
                    go(x, depth + 1, out);
                }
                pad(depth, out);
                out.push('}');
            }
            Value::Array(_) => out.push_str("[]"),
            Value::Object(_) => out.push_str("{}"),
            Value::String(s) => string(s, out),
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    go(v, 0, &mut out);
    out
}

/// What `freefall models --provider openrouter|vercel` prints (`cmd_models`).
/// The JSON and the model lines stay English; the header and hints follow
/// `lang`.
pub fn render(cat: &Catalog, vision: bool, tools: bool, as_json: bool, lang: Lang) -> String {
    let models = cat.filtered(vision, tools);
    if as_json {
        return dumps_indent1(&to_json(cat, &models)) + "\n";
    }
    let header = match lang {
        Lang::En => {
            let wants: Vec<&str> = [("take images", vision), ("call tools", tools)]
                .iter()
                .filter(|(_, on)| *on)
                .map(|(w, _)| *w)
                .collect();
            let wants = if wants.is_empty() {
                String::new()
            } else {
                format!(" that {}", wants.join(" and "))
            };
            format!(
                "{} models{wants}: {} of {} (catalog from {}, {})",
                cat.vendor,
                models.len(),
                cat.models.len(),
                cat.date(),
                cat.source
            )
        }
        Lang::Zh => {
            let wants: Vec<&str> = [("能看图", vision), ("能调用工具", tools)]
                .iter()
                .filter(|(_, on)| *on)
                .map(|(w, _)| *w)
                .collect();
            let wants = if wants.is_empty() {
                String::new()
            } else {
                format!("（{}）", wants.join("且"))
            };
            format!(
                "{} 模型{wants}：{} / {}（目录时间 {}，{}）",
                cat.vendor,
                models.len(),
                cat.models.len(),
                cat.date(),
                zh_source(&cat.source)
            )
        }
    };
    let mut out = header + "\n";
    for m in &models {
        let mark = if m.tested {
            lang.pick("  tested with Freefall", "  已用 Freefall 测试")
        } else {
            String::new()
        };
        let caps: Vec<&str> = [("images", m.vision), ("tools", m.tools)]
            .iter()
            .filter(|(_, on)| *on)
            .map(|(c, _)| *c)
            .collect();
        let caps = if caps.is_empty() {
            "-".to_string()
        } else {
            caps.join(",")
        };
        out += &format!("  {}:{:<48} {caps:<13}{mark}\n", cat.vendor, m.id);
    }
    if !vision || !tools {
        let cmd = format!("freefall models --provider {} --vision --tools", cat.vendor);
        out += &lang.pick(
            format!("Freefall needs both: {cmd}"),
            format!("Freefall 两样都需要：{cmd}"),
        );
        out.push('\n');
    }
    out
}

/// The catalog's source in Chinese: network, cache, stale cache (+ reason).
fn zh_source(source: &str) -> String {
    if let Some(reason) = source
        .strip_prefix("stale cache (network failed: ")
        .and_then(|r| r.strip_suffix(')'))
    {
        return format!("过期的缓存（联网失败：{reason}）");
    }
    match source {
        "network" => "刚从网上获取".into(),
        "network (cache write failed)" => "刚从网上获取（缓存写入失败）".into(),
        "cache" => "缓存".into(),
        other => other.into(),
    }
}
