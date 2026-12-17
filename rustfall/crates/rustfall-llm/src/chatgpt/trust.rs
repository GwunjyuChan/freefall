//! Finding the user's own agent CLIs (`codex`, `claude`, `agy`) and running
//! them with a trimmed environment (providers/chatgpt.py, accounts.py).
//!
//! A CLI is run only when nobody but root, admins or this user can replace
//! it: the file, its folder, and the file and folder a symlink points to.
//! The usual install folders are searched before PATH, and PATH entries that
//! are empty, relative or the current folder are never searched. Nothing is
//! ever installed or downloaded.
//!
//! Windows has no such ownership check here, so the lookup is skipped there
//! ([`ownership_issue`]), as in Python.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustfall_config::Env;
use tokio::io::AsyncReadExt;

/// Variables Codex gets: what it needs to run and reach the network, never
/// the brain's API keys or anything else. `LC_*` is kept too.
pub const ENV_KEEP: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "TERM",
    "CODEX_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "all_proxy",
    "__CF_USER_TEXT_ENCODING",
];

const SYSTEM_PATH: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Bytes of a status command's output that are read, at most.
pub const LIMIT: usize = 64 * 1024;

/// The home folder from `HOME` (`USERPROFILE` on Windows).
pub fn home(env: &dyn Env) -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env.get(var)
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Why no CLI can be trusted on this platform, or None.
pub fn ownership_issue() -> Option<&'static str> {
    if cfg!(unix) {
        None
    } else {
        Some(
            "Freefall could not find a trusted Codex CLI because file ownership checks are unavailable on this \
             platform. Choose another provider.",
        )
    }
}

/// Where agent CLIs usually live. Searched before PATH, so an earlier PATH
/// folder cannot shadow a normal install.
pub fn candidate_dirs(home: &Path) -> Vec<String> {
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    let mut dirs = vec![
        s(home.join(".local/bin")),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
        s(home.join(".npm-global/bin")),
        s(home.join(".bun/bin")),
        s(home.join(".volta/bin")),
        s(home.join(".cargo/bin")),
    ];
    let mut nvm: Vec<String> = std::fs::read_dir(home.join(".nvm/versions/node"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path().join("bin"))
                .filter(|p| p.exists())
                .map(s)
                .collect()
        })
        .unwrap_or_default();
    nvm.sort();
    nvm.reverse();
    dirs.extend(nvm);
    dirs
}

/// Owned by root or this user, not writable by others (or by a group other
/// than wheel/admin).
#[cfg(unix)]
pub fn safe_owner(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // Groups whose members can already act as root (macOS wheel, admin).
    const TRUSTED_GIDS: [u32; 2] = [0, 80];
    let Ok(st) = std::fs::metadata(path) else {
        return false;
    };
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let mode = st.mode();
    if (st.uid() != 0 && st.uid() != uid) || mode & 0o002 != 0 {
        return false;
    }
    mode & 0o020 == 0 || TRUSTED_GIDS.contains(&st.gid())
}

#[cfg(not(unix))]
pub fn safe_owner(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid NUL-terminated path; access only reads it.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn executable(_path: &Path) -> bool {
    false
}

/// `path` itself (absolute, unresolved) when it is an executable file that
/// nobody but root, admins or this user can replace. Else None.
pub fn trusted_executable(path: &Path) -> Option<String> {
    if !path.is_absolute() || ownership_issue().is_some() {
        return None;
    }
    let real = std::fs::canonicalize(path).ok()?;
    if !real.is_file() || !executable(&real) {
        return None;
    }
    let parent = path.parent()?;
    let real_parent = real.parent()?;
    [parent, real.as_path(), real_parent]
        .iter()
        .all(|p| safe_owner(p))
        .then(|| path.to_string_lossy().into_owned())
}

/// PATH folders that may be searched: absolute only, never empty, relative
/// or the current folder.
pub fn path_dirs(env: &dyn Env) -> Vec<String> {
    let cwd = std::env::current_dir().ok().and_then(|c| std::fs::canonicalize(c).ok());
    let sep = if cfg!(windows) { ';' } else { ':' };
    env.get("PATH")
        .unwrap_or_default()
        .split(sep)
        .filter(|e| !e.is_empty() && Path::new(e).is_absolute())
        .filter(|e| {
            let real = std::fs::canonicalize(e).unwrap_or_else(|_| PathBuf::from(e));
            cwd.as_ref() != Some(&real)
        })
        .map(str::to_string)
        .collect()
}

/// The first trusted `binary` in the usual folders, then PATH.
pub fn find_binary(binary: &str, env: &dyn Env, home: &Path) -> Option<String> {
    if ownership_issue().is_some() {
        return None;
    }
    let mut seen = Vec::new();
    for folder in candidate_dirs(home).into_iter().chain(path_dirs(env)) {
        if seen.contains(&folder) || !safe_owner(Path::new(&folder)) {
            continue;
        }
        if let Some(found) = trusted_executable(&Path::new(&folder).join(binary)) {
            return Some(found);
        }
        seen.push(folder);
    }
    None
}

/// Absolute path to the user's Codex CLI, or None. An explicit `codex_bin`
/// (config or FREEFALL_CODEX_BIN) must be an absolute path to a trusted
/// executable, and nothing else is tried.
pub fn find_codex(codex_bin: &str, env: &dyn Env, home: &Path) -> Option<String> {
    if ownership_issue().is_some() {
        return None;
    }
    let explicit = match codex_bin.trim() {
        "" => env.get("FREEFALL_CODEX_BIN").unwrap_or_default().trim().to_string(),
        s => s.to_string(),
    };
    if !explicit.is_empty() {
        let p = match explicit.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
            _ => PathBuf::from(&explicit),
        };
        return if p.is_absolute() { trusted_executable(&p) } else { None };
    }
    find_binary("codex", env, home)
}

/// A trimmed environment for an agent CLI. PATH holds only trusted folders:
/// where it was found, where it really lives (an npm install runs
/// `#!/usr/bin/env node`), the usual install folders and the system ones.
pub fn child_env(exe: &str, env: &dyn Env, home: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for name in env.names() {
        if (ENV_KEEP.contains(&name.as_str()) || name.starts_with("LC_"))
            && let Some(v) = env.get(&name)
        {
            out.insert(name, v);
        }
    }
    // An Env that cannot list its names still passes the fixed ones.
    for name in ENV_KEEP {
        if !out.contains_key(*name)
            && let Some(v) = env.get(name)
        {
            out.insert(name.to_string(), v);
        }
    }
    let exe = Path::new(exe);
    let dir = |p: &Path| p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let mut folders = vec![dir(exe), dir(&real)];
    folders.extend(candidate_dirs(home));
    folders.extend(SYSTEM_PATH.iter().map(|s| s.to_string()));
    let mut path: Vec<String> = Vec::new();
    for f in folders {
        if !path.contains(&f) && Path::new(&f).is_dir() && safe_owner(Path::new(&f)) {
            path.push(f);
        }
    }
    out.insert("PATH".into(), path.join(if cfg!(windows) { ";" } else { ":" }));
    out
}

/// What a finished CLI command left: exit code (-1 when killed by a
/// signal), stdout and stderr, each cut at [`LIMIT`] bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Run a CLI command with `env` as its whole environment and `cwd` (the home
/// folder) as its working folder, in its own process group. None when it
/// could not start or ran past `timeout` (then the whole group is killed).
pub async fn run(argv: &[String], env: &BTreeMap<String, String>, cwd: &Path, timeout: Duration) -> Option<Ran> {
    let (exe, args) = argv.split_first()?;
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let mut out = child.stdout.take()?;
    let mut err = child.stderr.take()?;
    let read = async move {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let ra = async {
            let _ = (&mut out).take(LIMIT as u64).read_to_end(&mut a).await;
            // Drain the rest so the CLI never blocks on a full pipe.
            let _ = tokio::io::copy(&mut out, &mut tokio::io::sink()).await;
        };
        let rb = async {
            let _ = (&mut err).take(LIMIT as u64).read_to_end(&mut b).await;
            let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
        };
        tokio::join!(ra, rb);
        let status = child.wait().await.ok()?;
        Some(Ran {
            code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&a).into_owned(),
            stderr: String::from_utf8_lossy(&b).into_owned(),
        })
    };
    match tokio::time::timeout(timeout, read).await {
        Ok(r) => r,
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = pid {
                // SAFETY: signals the group this command started; no memory involved.
                unsafe {
                    libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            #[cfg(not(unix))]
            let _ = pid;
            None
        }
    }
}
