//! Built-in updates (update.py): find, fetch and prove a newer Freefall
//! release.
//!
//! Nothing here runs on its own. The app (or `rustfall update ...`) calls it
//! only after the user asked: "Check for Updates..." or the opt-in daily
//! check.
//!
//! What a check sends: one GET to the GitHub releases API with two headers,
//! `Accept` and `User-Agent: Freefall-update-check`. No cookies, no auth, no
//! body, no machine or user id. A download adds GETs for the signed
//! manifest, its signature and the installer, all from the same public
//! release. Unlike the Python brain, requests to GitHub go through the
//! system proxy when one is set (the trust below does not depend on the
//! connection).
//!
//! What makes an update trusted:
//! 1. The release's `freefall-update.json` is signed with Ed25519 by a key
//!    that is NOT stored on GitHub, and verifies against a public key shipped
//!    in this build (src/freefall/update_keys.json, the same file as the
//!    Python brain). No key in this build: no verified updates.
//! 2. The manifest names the installer's SHA-256 and size; the download is
//!    capped at that size and kept only when its hash matches.
//! 3. Only a strictly newer vX.Y.Z release is offered, from GitHub over
//!    HTTPS, following redirects only to GitHub hosts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use rustfall_brain::decide::structured::py_dumps;
use serde_json::{Map, Value, json};

/// The public repo the releases come from (update.py FEED_REPO).
pub const FEED_REPO: &str = "walidboulanouar/freefall";
pub const USER_AGENT: &str = "Freefall-update-check";
/// Seconds per connect and per read.
pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const MANIFEST_NAME: &str = "freefall-update.json";
pub const SIGNATURE_NAME: &str = "freefall-update.json.sig";
pub const MAX_API_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
pub const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;
/// A manifest asking for more is refused.
pub const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 5;
pub const GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
pub const PLATFORMS: &[&str] = &["macos-arm64", "windows-x64", "linux-x86_64"];
/// The update keys shipped in this build (the Python brain's file).
pub const SHIPPED_KEYS: &str = include_str!("../../../../src/freefall/update_keys.json");

/// End to end tests only: a fake GitHub on this machine. Honoured only for
/// a loopback address, and only then is a test key file read; the real feed
/// always uses the keys shipped in this build.
pub const TEST_FEED_ENV: &str = "FREEFALL_UPDATE_TEST_FEED";
pub const TEST_KEYS_ENV: &str = "FREEFALL_UPDATE_TEST_KEYS";

const TOP_KEYS: &[&str] = &["schema", "version", "tag", "published", "notes_url", "assets"];

fn asset_keys(platform: &str) -> Option<&'static [&'static str]> {
    match platform {
        "macos-arm64" => Some(&["name", "sha256", "size", "team_id"]),
        "windows-x64" => Some(&["name", "sha256", "size", "publisher"]),
        "linux-x86_64" => Some(&["name", "sha256", "size"]),
        _ => None,
    }
}

/// A refusal or failure, in plain words for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateError(pub String);

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UpdateError {}

fn err<T>(text: impl Into<String>) -> Result<T, UpdateError> {
    Err(UpdateError(text.into()))
}

// ------------------------------------------------------------------- repr

/// Python's `repr()` of a JSON value, for error messages.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) => py_float(f),
            _ => n.to_string(),
        },
        Value::String(s) => py_repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}: {}", py_repr_str(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn py_float(f: f64) -> String {
    if f.is_finite() && f == f.trunc() && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

fn printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    !(c.is_control()
        || c.is_whitespace()
        || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
        || ('\u{e000}'..='\u{f8ff}').contains(&c))
}

/// Python's `repr()` of a string.
pub fn py_repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if printable(c) => out.push(c),
            c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push(quote);
    out
}

// --------------------------------------------------------------- the feed

/// Where the update keys come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keys {
    /// The keys shipped in this build.
    Shipped,
    /// A key file (the loopback test feed only).
    File(PathBuf),
}

/// Where releases are listed and downloaded, and which hosts may answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    pub repo: String,
    pub api_base: String,
    pub download_base: String,
    /// `host` or `host:port`.
    pub allowed: Vec<String>,
    pub scheme: String,
    pub keys: Keys,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            repo: FEED_REPO.into(),
            api_base: "https://api.github.com".into(),
            download_base: "https://github.com".into(),
            allowed: GITHUB_HOSTS.iter().map(|h| h.to_string()).collect(),
            scheme: "https".into(),
            keys: Keys::Shipped,
        }
    }
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl Feed {
    pub fn releases_api(&self) -> String {
        format!("{}/repos/{}/releases?per_page=20", self.api_base, self.repo)
    }

    pub fn releases_page(&self) -> String {
        format!("{}/{}/releases", self.download_base, self.repo)
    }

    pub fn asset_url(&self, tag: &str, name: &str) -> String {
        format!("{}/{}/releases/download/{tag}/{name}", self.download_base, self.repo)
    }

    /// Refuse a URL outside the feed's scheme and hosts, or with a login.
    pub fn check_url(&self, url: &str) -> Result<(), UpdateError> {
        let parsed = url::Url::parse(url).ok();
        let scheme = parsed.as_ref().map_or_else(
            || url.split_once("://").map_or("", |(s, _)| s).to_ascii_lowercase(),
            |u| u.scheme().to_string(),
        );
        let host = parsed
            .as_ref()
            .and_then(|u| u.host_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        // The port as written: the url crate drops a default one (":443").
        let authority = url
            .split_once("://")
            .map_or("", |(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""));
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let port = hostport
            .rsplit_once(':')
            .filter(|(h, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && !h.ends_with('['))
            .and_then(|(_, p)| p.parse::<u16>().ok());
        let netloc = match port {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        let login = parsed
            .as_ref()
            .is_some_and(|u| !u.username().is_empty() || u.password().is_some());
        if scheme != self.scheme || !self.allowed.contains(&netloc) || login {
            let shown = if netloc.is_empty() { "?" } else { &netloc };
            return err(format!(
                "Refused a download from {scheme}://{shown}: updates come only from GitHub over HTTPS."
            ));
        }
        Ok(())
    }

    /// A fake GitHub on this machine (tests). Refuses any other address.
    pub fn loopback(base: &str, keys: Keys, repo: &str) -> Result<Self, UpdateError> {
        let trimmed = base.trim_end_matches('/');
        let refuse = || {
            err(format!(
                "{TEST_FEED_ENV} must be http://127.0.0.1:PORT, got {}",
                py_repr_str(base)
            ))
        };
        let Ok(u) = url::Url::parse(trimmed) else {
            return refuse();
        };
        let host = u.host_str().unwrap_or("").to_ascii_lowercase();
        let Some(port) = u.port() else { return refuse() };
        if u.scheme() != "http" || !is_loopback(&host) {
            return refuse();
        }
        let netloc = format!("{host}:{port}");
        let root = format!("http://{netloc}");
        Ok(Self {
            repo: repo.into(),
            api_base: format!("{root}/api"),
            download_base: root,
            allowed: vec![netloc],
            scheme: "http".into(),
            keys,
        })
    }

    /// The real feed, or the loopback test feed when `FREEFALL_UPDATE_TEST_FEED` is set.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Self, UpdateError> {
        let Some(test) = get(TEST_FEED_ENV).filter(|v| !v.is_empty()) else {
            return Ok(Self::default());
        };
        let keys = get(TEST_KEYS_ENV)
            .filter(|v| !v.is_empty())
            .map_or(Keys::Shipped, |p| Keys::File(PathBuf::from(p)));
        eprintln!("note: update feed is the local test feed {test}");
        Self::loopback(&test, keys, FEED_REPO)
    }

    fn client(&self) -> reqwest::Client {
        let mut b = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(TIMEOUT)
            .read_timeout(TIMEOUT)
            .http1_only();
        if self.scheme == "http" {
            // The loopback test feed: never through a proxy.
            b = b.no_proxy();
        }
        b.build().expect("HTTP client builds")
    }
}

// -------------------------------------------------------------------- HTTP

fn network_words(e: &reqwest::Error) -> String {
    let mut chain = e.to_string().to_lowercase();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        chain.push(' ');
        chain.push_str(&s.to_string().to_lowercase());
        src = s.source();
    }
    if e.is_timeout() || chain.contains("timed out") {
        "GitHub did not answer within 10 seconds. Check your connection and try again.".into()
    } else if ["certificate", "tls", "ssl", "handshake"]
        .iter()
        .any(|w| chain.contains(w))
    {
        "The secure connection to GitHub failed, so nothing was downloaded.".into()
    } else {
        "Could not reach GitHub. Check your connection and try again.".into()
    }
}

/// GET `url`, following redirects only to allowed hosts.
async fn open(
    feed: &Feed,
    client: &reqwest::Client,
    url: &str,
    accept: &str,
) -> Result<reqwest::Response, UpdateError> {
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        feed.check_url(&url)?;
        // Exactly two headers of our own: no cookies, no auth, no body.
        let resp = client
            .get(&url)
            .header("Accept", accept)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| UpdateError(network_words(&e)))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = resp
                .headers()
                .get("Location")
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
            else {
                return err("GitHub sent a redirect without a destination.");
            };
            url = url::Url::parse(&url)
                .and_then(|base| base.join(location))
                .map(|u| u.to_string())
                .unwrap_or_else(|_| location.to_string());
            continue;
        }
        return match status {
            200 => Ok(resp),
            404 => err("The release or one of its files was not found on GitHub."),
            403 | 429 => err("GitHub is limiting requests right now. Try again in an hour."),
            s => err(format!("GitHub answered {s}. Try again later.")),
        };
    }
    err("Too many redirects from GitHub.")
}

async fn fetch(
    feed: &Feed,
    client: &reqwest::Client,
    url: &str,
    cap: u64,
    accept: &str,
) -> Result<Vec<u8>, UpdateError> {
    let mut resp = open(feed, client, url, accept).await?;
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| UpdateError(network_words(&e)))? {
        out.extend_from_slice(&chunk);
        if out.len() as u64 > cap {
            return err("A file from GitHub was larger than allowed, so it was refused.");
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- versions

pub type Version = (u32, u32, u32);

fn semver_part(s: &str) -> Option<u32> {
    let ok =
        !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    ok.then(|| s.parse().ok()).flatten()
}

fn semver(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let v = (
        semver_part(parts.next()?)?,
        semver_part(parts.next()?)?,
        semver_part(parts.next()?)?,
    );
    parts.next().is_none().then_some(v)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// "1.2.3" -> (1, 2, 3).
pub fn parse_version(text: &str) -> Result<Version, UpdateError> {
    semver(py_strip(text)).ok_or_else(|| UpdateError(format!("{} is not a version like 1.2.3.", py_repr_str(text))))
}

/// "v1.2.3" -> (1, 2, 3); None for any other tag.
pub fn tag_version(tag: &str) -> Option<Version> {
    tag.strip_prefix('v').and_then(semver)
}

/// "macos-arm64", "windows-x64", "linux-x86_64", else "<system>-<machine>".
pub fn platform_id(system: &str, machine: &str) -> String {
    let (system, machine) = (system.to_lowercase(), machine.to_lowercase());
    match (system.as_str(), machine.as_str()) {
        ("darwin", "arm64" | "aarch64") => "macos-arm64".into(),
        ("windows", "amd64" | "x86_64") => "windows-x64".into(),
        ("linux", "x86_64" | "amd64") => "linux-x86_64".into(),
        _ => format!("{system}-{machine}"),
    }
}

/// This computer's platform id.
pub fn this_platform() -> String {
    let system = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    platform_id(system, std::env::consts::ARCH)
}

// -------------------------------------------------------------------- keys

const DAMAGED: &str = "This build's update key file is damaged, so no update can be verified.";

/// Raw 32-byte Ed25519 public keys from a key file's text. An empty list:
/// none. Format: {"schema": 1, "keys": [{"id": "2026-12", "ed25519": "<base64>"}]}
pub fn parse_keys(text: &str) -> Result<Vec<[u8; 32]>, UpdateError> {
    let data: Value = serde_json::from_str(text).map_err(|_| UpdateError(DAMAGED.into()))?;
    let Some(entries) = data.get("keys").and_then(Value::as_array) else {
        return err(DAMAGED);
    };
    let mut keys = Vec::new();
    for e in entries {
        let raw = e.get("ed25519").and_then(Value::as_str).unwrap_or("");
        let key = base64::engine::general_purpose::STANDARD
            .decode(raw)
            .unwrap_or_default();
        let Ok(key) = <[u8; 32]>::try_from(key.as_slice()) else {
            return err("This build's update key file has a key that is not an Ed25519 public key.");
        };
        keys.push(key);
    }
    Ok(keys)
}

pub fn load_keys(keys: &Keys) -> Result<Vec<[u8; 32]>, UpdateError> {
    match keys {
        Keys::Shipped => parse_keys(SHIPPED_KEYS),
        Keys::File(path) => match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => err(DAMAGED),
            Ok(bytes) => parse_keys(&String::from_utf8(bytes).map_err(|_| UpdateError(DAMAGED.into()))?),
        },
    }
}

/// The manifest's Ed25519 signature (base64, whitespace ignored) by any of `keys`.
pub fn verify_signature(manifest: &[u8], signature_b64: &[u8], keys: &[[u8; 32]]) -> Result<(), UpdateError> {
    if keys.is_empty() {
        return err("This build has no update key, so no update can be verified.");
    }
    let unreadable = "The update's signature is not readable, so the update was refused.";
    let compact: Vec<u8> = signature_b64
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let Ok(sig) = base64::engine::general_purpose::STANDARD.decode(&compact) else {
        return err(unreadable);
    };
    if sig.len() != 64 {
        return err(unreadable);
    }
    for key in keys {
        let pk = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key);
        if pk.verify(manifest, &sig).is_ok() {
            return Ok(());
        }
    }
    err("The update is not signed by Freefall's update key, so it was refused.")
}

// ---------------------------------------------------------------- manifest

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub platform: String,
    pub name: String,
    pub sha256: String,
    pub size: u64,
    pub team_id: Option<String>,
    pub publisher: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub tag: String,
    pub published: String,
    pub notes_url: String,
    /// In the manifest's order.
    pub assets: Vec<Asset>,
}

fn same_keys(m: &Map<String, Value>, want: &[&str]) -> bool {
    m.len() == want.len() && want.iter().all(|k| m.contains_key(*k))
}

fn asset_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c))
        && !name.contains("..")
}

fn is_int(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.is_i64() || n.is_u64())
}

/// Schema 1 exactly (shared with the release workflow). Anything else is refused.
pub fn parse_manifest(raw: &[u8]) -> Result<Manifest, UpdateError> {
    let bad = "The update's manifest is not valid, so the update was refused";
    let fail = |what: String| UpdateError(format!("{bad} ({what})."));
    let text = std::str::from_utf8(raw).map_err(|_| fail("not JSON".into()))?;
    let data: Value = serde_json::from_str(text).map_err(|_| fail("not JSON".into()))?;
    let Some(data) = data.as_object().filter(|m| same_keys(m, TOP_KEYS)) else {
        return Err(fail("unexpected fields".into()));
    };
    let schema = &data["schema"];
    if schema.is_boolean() || schema.as_f64() != Some(1.0) {
        return Err(fail(format!("schema {}, this build reads 1", py_repr(schema))));
    }
    let (version, tag) = (&data["version"], &data["tag"]);
    let version_ok = version.as_str().is_some_and(|v| semver(v).is_some());
    if !version_ok || tag.as_str() != version.as_str().map(|v| format!("v{v}")).as_deref() {
        return Err(fail(format!("version {}, tag {}", py_repr(version), py_repr(tag))));
    }
    for k in ["published", "notes_url"] {
        if !data[k].is_string() {
            return Err(fail(k.into()));
        }
    }
    let Some(assets_in) = data["assets"].as_object() else {
        return Err(fail("assets".into()));
    };
    let mut assets = Vec::new();
    for (plat, a) in assets_in {
        let Some(a) = asset_keys(plat).and_then(|keys| a.as_object().filter(|a| same_keys(a, keys))) else {
            return Err(fail(format!("asset {}", py_repr_str(plat))));
        };
        let (name, digest, size) = (&a["name"], &a["sha256"], &a["size"]);
        let Some(name_s) = name.as_str().filter(|n| asset_name_ok(n)) else {
            return Err(fail(format!("asset name {}", py_repr(name))));
        };
        let digest_ok = digest
            .as_str()
            .is_some_and(|d| d.len() == 64 && d.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
        if !digest_ok {
            return Err(fail(format!("sha256 of {name_s}")));
        }
        let size_ok = is_int(size) && size.as_u64().is_some_and(|s| s > 0 && s <= MAX_ASSET_BYTES);
        if !size_ok {
            return Err(fail(format!("size of {name_s}")));
        }
        let mut extra: [(&str, Option<String>); 2] = [("team_id", None), ("publisher", None)];
        for (k, out) in extra.iter_mut() {
            match a.get(*k) {
                None | Some(Value::Null) => {}
                Some(Value::String(v)) if !v.is_empty() && v.chars().count() <= 200 => *out = Some(v.clone()),
                Some(_) => return Err(fail(format!("{k} of {name_s}"))),
            }
        }
        if let Some(t) = &extra[0].1
            && !(t.len() == 10 && t.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
        {
            return Err(fail(format!("team_id of {name_s}")));
        }
        let [(_, team_id), (_, publisher)] = extra;
        assets.push(Asset {
            platform: plat.clone(),
            name: name_s.to_string(),
            sha256: digest.as_str().unwrap_or("").to_string(),
            size: size.as_u64().unwrap_or(0),
            team_id,
            publisher,
        });
    }
    Ok(Manifest {
        version: version.as_str().unwrap_or("").to_string(),
        tag: tag.as_str().unwrap_or("").to_string(),
        published: data["published"].as_str().unwrap_or("").to_string(),
        notes_url: data["notes_url"].as_str().unwrap_or("").to_string(),
        assets,
    })
}

// ------------------------------------------------------------------- check

/// A verified, newer release for this platform.
#[derive(Clone, Debug)]
pub struct Found {
    pub manifest: Manifest,
    pub asset: Asset,
    pub release_url: String,
}

impl Found {
    pub fn as_json(&self, current: &str, feed: &Feed) -> Map<String, Value> {
        let (m, a) = (&self.manifest, &self.asset);
        let out = json!({
            "status": "available",
            "current": current,
            "version": m.version,
            "tag": m.tag,
            "published": m.published,
            "notes_url": self.release_url,
            "releases_url": feed.releases_page(),
            "platform": a.platform,
            "asset": {
                "name": a.name,
                "size": a.size,
                "sha256": a.sha256,
                "team_id": a.team_id,
                "publisher": a.publisher,
            },
        });
        out.as_object().cloned().unwrap_or_default()
    }
}

/// The newest published (not draft, not prerelease) release whose tag is
/// vX.Y.Z strictly newer than `current` and that carries the manifest and
/// its signature. Never an older or equal one.
pub fn pick_release(releases: &Value, current: Version) -> Option<Map<String, Value>> {
    let mut best: Option<Map<String, Value>> = None;
    let mut best_v = current;
    for r in releases.as_array().into_iter().flatten() {
        let Some(r) = r.as_object() else { continue };
        if r.get("draft") != Some(&Value::Bool(false)) || r.get("prerelease") != Some(&Value::Bool(false)) {
            continue;
        }
        let Some(v) = tag_version(r.get("tag_name").and_then(Value::as_str).unwrap_or("")) else {
            continue;
        };
        if v <= best_v {
            continue;
        }
        let names: Vec<&str> = r
            .get("assets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| a.get("name").and_then(Value::as_str))
            .collect();
        if names.contains(&MANIFEST_NAME) && names.contains(&SIGNATURE_NAME) {
            best = Some(r.clone());
            best_v = v;
        }
    }
    best
}

/// What a check found.
pub enum Outcome {
    Found(Found),
    /// up_to_date or no_build: status, message and fields.
    Answer(Map<String, Value>),
}

async fn find(
    feed: &Feed,
    client: &reqwest::Client,
    current: Version,
    platform: &str,
    keys: &[[u8; 32]],
) -> Result<Outcome, UpdateError> {
    let raw = fetch(
        feed,
        client,
        &feed.releases_api(),
        MAX_API_BYTES,
        "application/vnd.github+json",
    )
    .await?;
    let releases: Value = serde_json::from_slice(&raw)
        .map_err(|_| UpdateError("GitHub's answer was not readable. Try again later.".into()))?;
    let Some(rel) = pick_release(&releases, current) else {
        let mut m = Map::new();
        m.insert("status".into(), json!("up_to_date"));
        m.insert("message".into(), json!("Freefall is up to date."));
        return Ok(Outcome::Answer(m));
    };
    let tag = rel.get("tag_name").and_then(Value::as_str).unwrap_or("").to_string();
    let octet = "application/octet-stream";
    let manifest_raw = fetch(
        feed,
        client,
        &feed.asset_url(&tag, MANIFEST_NAME),
        MAX_MANIFEST_BYTES,
        octet,
    )
    .await?;
    let sig = fetch(
        feed,
        client,
        &feed.asset_url(&tag, SIGNATURE_NAME),
        MAX_SIGNATURE_BYTES,
        octet,
    )
    .await?;
    // Before anything in it is trusted.
    verify_signature(&manifest_raw, &sig, keys)?;
    let m = parse_manifest(&manifest_raw)?;
    if m.tag != tag {
        return err(format!(
            "The signed manifest is for {}, not {tag}, so the update was refused.",
            m.tag
        ));
    }
    if parse_version(&m.version)? <= current {
        return err("The update would go back to an older version, so it was refused.");
    }
    let Some(asset) = m.assets.iter().find(|a| a.platform == platform).cloned() else {
        let mut out = Map::new();
        out.insert("status".into(), json!("no_build"));
        out.insert("version".into(), json!(m.version));
        out.insert(
            "message".into(),
            json!(format!(
                "Freefall {} has no build for this computer ({platform}).",
                m.version
            )),
        );
        return Ok(Outcome::Answer(out));
    };
    let release_url = format!("{}/{}/releases/tag/{tag}", feed.download_base, feed.repo);
    Ok(Outcome::Found(Found {
        manifest: m,
        asset,
        release_url,
    }))
}

/// Ask GitHub once and say whether a verified newer release exists:
/// `status` available | up_to_date | no_key | no_build.
pub async fn check(current_version: &str, platform: &str, feed: &Feed) -> Result<Map<String, Value>, UpdateError> {
    let current = parse_version(current_version)?;
    let mut base = Map::new();
    base.insert("current".into(), json!(current_version));
    base.insert("platform".into(), json!(platform));
    base.insert("releases_url".into(), json!(feed.releases_page()));
    let keys = load_keys(&feed.keys)?;
    if keys.is_empty() {
        // Nothing could be verified, so nothing is asked.
        base.insert("status".into(), json!("no_key"));
        base.insert(
            "message".into(),
            json!(
                "This build has no update key, so it cannot verify updates. Download new versions from the releases page."
            ),
        );
        return Ok(base);
    }
    match find(feed, &feed.client(), current, platform, &keys).await? {
        Outcome::Answer(a) => {
            base.extend(a);
            Ok(base)
        }
        Outcome::Found(f) => Ok(f.as_json(current_version, feed)),
    }
}

fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Check again, then stream the installer into `to_dir` with the manifest's
/// size as a hard cap and keep it only when its SHA-256 matches. Writes
/// nothing outside `to_dir`; a failed download leaves no file.
pub async fn download(
    current_version: &str,
    to_dir: &Path,
    platform: &str,
    feed: &Feed,
    mut progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<Map<String, Value>, UpdateError> {
    let current = parse_version(current_version)?;
    let keys = load_keys(&feed.keys)?;
    if keys.is_empty() {
        return err("This build has no update key, so it cannot verify updates.");
    }
    let client = feed.client();
    let found = match find(feed, &client, current, platform, &keys).await? {
        Outcome::Answer(a) => {
            return err(a.get("message").and_then(Value::as_str).unwrap_or("").to_string());
        }
        Outcome::Found(f) => f,
    };
    let a = &found.asset;
    let write_failed = |e: std::io::Error| UpdateError(format!("Could not save the update: {e}"));
    make_private_dir(to_dir).map_err(write_failed)?;
    let final_path = to_dir.join(&a.name);
    let mut part = tempfile::Builder::new()
        .prefix(".download-")
        .suffix(".part")
        .tempfile_in(to_dir)
        .map_err(write_failed)?;
    let mut resp = open(
        feed,
        &client,
        &feed.asset_url(&found.manifest.tag, &a.name),
        "application/octet-stream",
    )
    .await?;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut got: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| UpdateError(network_words(&e)))? {
        got += chunk.len() as u64;
        if got > a.size {
            return err("The download was larger than the signed manifest says, so it was refused and deleted.");
        }
        digest.update(&chunk);
        std::io::Write::write_all(&mut part, &chunk).map_err(write_failed)?;
        if let Some(p) = progress.as_mut() {
            p(got, a.size);
        }
    }
    drop(resp);
    if got != a.size {
        return err("The download stopped early. Try again.");
    }
    let hex: String = digest.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if hex != a.sha256 {
        return err("The download does not match the signed manifest (SHA-256), so it was refused and deleted.");
    }
    part.persist(&final_path).map_err(|e| write_failed(e.error))?;
    let mut out = found.as_json(current_version, feed);
    out.insert("status".into(), json!("downloaded"));
    out.insert("path".into(), json!(final_path.to_string_lossy()));
    Ok(out)
}

// --------------------------------------------------------------------- CLI

/// What `update check|download` was asked.
#[derive(Clone, Debug, Default)]
pub struct Args {
    /// "check" or "download".
    pub cmd: String,
    pub json: bool,
    pub current: Option<String>,
    pub platform: Option<String>,
    pub to: Option<PathBuf>,
    pub progress: bool,
}

fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sort_keys(&m[k]))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// `json.dumps(v, sort_keys=True)`.
pub fn dumps_sorted(v: &Value) -> String {
    py_dumps(&sort_keys(v))
}

fn sentence(out: &Map<String, Value>) -> String {
    let s = |k: &str| out.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if s("status") == "downloaded" {
        return format!("Freefall {} downloaded and verified: {}", s("version"), s("path"));
    }
    format!(
        "Freefall {} is available (you have {}). Notes: {}",
        s("version"),
        s("current"),
        s("notes_url")
    )
}

/// The result of `update check|download`: the JSON object, and whether it
/// is a refusal or failure (exit 1).
pub async fn run(args: &Args, feed: Result<Feed, UpdateError>, own_version: &str) -> Map<String, Value> {
    let current = args.current.clone().unwrap_or_else(|| own_version.to_string());
    let platform = args.platform.clone().unwrap_or_else(this_platform);
    let result = async {
        let feed = feed?;
        if args.cmd == "check" {
            return check(&current, &platform, &feed).await;
        }
        let to = args.to.clone().unwrap_or_default();
        let mut last: Option<u64> = None;
        let mut report = |got: u64, total: u64| {
            let pct = got * 100 / total.max(1);
            if last != Some(pct) {
                last = Some(pct);
                eprintln!("{}", py_dumps(&json!({"progress": got, "total": total})));
            }
        };
        let progress: Option<&mut dyn FnMut(u64, u64)> = if args.progress { Some(&mut report) } else { None };
        download(&current, &to, &platform, &feed, progress).await
    }
    .await;
    match result {
        Ok(out) => out,
        Err(e) => {
            // The releases page, so the app can offer "View releases".
            let mut out = Map::new();
            out.insert("status".into(), json!("error"));
            out.insert("current".into(), json!(current));
            out.insert("error".into(), json!(e.0));
            out.insert("releases_url".into(), json!(Feed::default().releases_page()));
            out
        }
    }
}

/// What the command prints: one JSON object, or a sentence.
pub fn render(out: &Map<String, Value>, as_json: bool) -> String {
    if as_json {
        return dumps_sorted(&Value::Object(out.clone()));
    }
    let pick = |k: &str| out.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    pick("error")
        .or_else(|| pick("message"))
        .map(str::to_string)
        .unwrap_or_else(|| sentence(out))
}

/// Exit code: 1 for a refusal or failure, 0 for any answer.
pub fn failed(out: &Map<String, Value>) -> bool {
    out.get("status").and_then(Value::as_str) == Some("error")
}
