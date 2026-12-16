//! Pointer lanes (`src/freefall/point/`): the planner writes
//! `point "Click the Search button"` and a fast pointer model does the
//! mouse work, returning ordinary command lines that go through the safety
//! gate and the client like any other.
//!
//! ```text
//! pointer = ""                          off (default)
//! pointer = "dexter"                    dexter-server at FREEFALL_DEXTER_URL
//! pointer = "dexter:ws://host:8765/ws"  dexter-server at that URL
//! ```

use std::sync::Arc;

use rustfall_brain::point::Pointer;
use rustfall_config::{Config, Env, split_spec};

pub mod dexter;
pub mod gestures;
pub mod wire;

pub use dexter::{DexterPointer, Guard, check_url, cleartext_remote};

/// The pointer is off: unset, "off" or "none".
pub fn is_off(spec: &str) -> bool {
    let s = spec.trim().to_lowercase();
    s.is_empty() || s == "off" || s == "none"
}

/// The dexter-server URL for a pointer spec, checked.
pub fn pointer_url(spec: &str, cfg: &Config) -> Result<String, String> {
    let (vendor, rest) = split_spec(spec);
    if vendor != "dexter" {
        return Err(format!(
            "unknown pointer {} (use dexter or dexter:ws://host:port/ws)",
            rustfall_brain::commands::text::py_repr(spec)
        ));
    }
    let url = if rest.is_empty() { cfg.dexter_url.clone() } else { rest };
    if url.is_empty() {
        return Err("pointer dexter needs FREEFALL_DEXTER_URL (for example ws://127.0.0.1:8770/ws)".into());
    }
    check_url(&url)?;
    if cleartext_remote(&url) && !cfg.dexter_allow_cleartext {
        return Err(format!(
            "{url} would send app frames to another host unencrypted. Use wss:// or an SSH tunnel to a 127.0.0.1 \
             port, or set FREEFALL_DEXTER_ALLOW_CLEARTEXT=1 on a network you trust"
        ));
    }
    Ok(url)
}

/// `privacy.check` against `pointer_guard_box`, or None when unset.
pub fn guard_for(cfg: &Config) -> Result<Option<Guard>, String> {
    if cfg.pointer_guard_box.is_empty() {
        return Ok(None);
    }
    let parts: Result<Vec<i64>, _> = cfg
        .pointer_guard_box
        .split(',')
        .map(|v| v.trim().parse::<i64>())
        .collect();
    match parts.as_deref() {
        Ok(&[x0, y0, x1, y1]) => Ok(Some(dexter::box_guard((x0, y0, x1, y1)))),
        _ => Err("pointer_guard_box must be x0,y0,x1,y1".into()),
    }
}

/// The configured pointer lane, or None when it is off.
pub fn get_pointer(spec: &str, cfg: &Config, env: &dyn Env) -> Result<Option<Arc<dyn Pointer>>, String> {
    if is_off(spec) {
        return Ok(None);
    }
    let mut p = DexterPointer::new(&pointer_url(spec, cfg)?, cfg.api_key("dexter", env))?;
    p.max_seconds = cfg.pointer_max_seconds;
    p.max_presses = cfg.pointer_max_presses;
    p.guard = guard_for(cfg)?;
    Ok(Some(Arc::new(p)))
}

/// The doctor's line for the pointer lane: (status, fix). Sends no frames.
pub async fn check(cfg: &Config, env: &dyn Env) -> (String, Option<String>) {
    if is_off(&cfg.pointer) {
        return (
            "off (optional: FREEFALL_POINTER=dexter and FREEFALL_DEXTER_URL=ws://host:port/ws)".into(),
            None,
        );
    }
    let url = match pointer_url(&cfg.pointer, cfg) {
        Ok(u) => u,
        Err(e) => {
            return (
                format!("MISCONFIGURED: {e}"),
                Some(format!("The pointer lane is on but {e}.")),
            );
        }
    };
    let probe = match DexterPointer::new(&url, cfg.api_key("dexter", env)) {
        Ok(p) => p.probe(std::time::Duration::from_secs(3)).await,
        Err(e) => Err(e),
    };
    match probe {
        Err(e) => (
            format!("NOT REACHABLE: {e}"),
            Some(format!(
                "The pointer lane is on but no dexter-server answers at {url}. Start one (on a Mac: dexter-server \
                 serve --host 127.0.0.1 --port 8770 --device mlx), fix FREEFALL_DEXTER_URL, or unset \
                 FREEFALL_POINTER."
            )),
        ),
        Ok(status) => {
            let mut line = format!("{url} ok, {status}");
            if cleartext_remote(&url) {
                line += " (WARNING: ws:// to another host sends app frames unencrypted; use wss:// or an SSH tunnel)";
            }
            (line + ". Frames flow only from a client with a target app.", None)
        }
    }
}
