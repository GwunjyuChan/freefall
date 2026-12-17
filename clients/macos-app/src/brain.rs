//! Starting the Rustfall brain the app talks to: find the binary, start
//! `rustfall serve` on a free loopback port, read its `PORT n` line.
//!
//! The brain gets the app's environment (API keys stay in environment
//! variables, never arguments) plus the chosen local server's address, and
//! quits when the app closes its stdin (`--exit-with-stdin`), so a crashed
//! app never leaves a brain behind.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::settings::Settings;

pub const BRAIN_EXE: &str = "rustfall";

/// The brain to start: the one bundled in the app (`Contents/Resources/brain/rustfall`,
/// as the DMG ships it), then the one `scripts/install.sh` puts in
/// `~/.freefall/bin`, then `rustfall` on PATH.
pub fn find(
    exe_dir: Option<&Path>,
    home: Option<&Path>,
    path_env: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir {
        // …/Freefall.app/Contents/MacOS -> …/Contents/Resources/brain/rustfall
        if let Some(contents) = dir.parent() {
            candidates.push(contents.join("Resources/brain").join(BRAIN_EXE));
        }
        candidates.push(dir.join(BRAIN_EXE));
    }
    if let Some(h) = home {
        candidates.push(h.join(".freefall/bin").join(BRAIN_EXE));
    }
    if let Some(p) = path_env {
        candidates.extend(std::env::split_paths(p).map(|d| d.join(BRAIN_EXE)));
    }
    candidates.into_iter().find(|c| c.is_absolute() && exists(c))
}

/// `rustfall serve` arguments. The provider spec is one argument and was
/// checked (no flag, no whitespace) when the user set it.
pub fn serve_args(settings: &Settings) -> Vec<String> {
    let mut args = vec![
        "serve".into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        "0".into(),
        "--provider".into(),
        settings.provider_spec(),
        "--exit-with-stdin".into(),
    ];
    let stt = settings.stt.trim();
    if !stt.is_empty() {
        args.extend(["--stt".to_string(), stt.to_string()]);
    }
    args
}

pub fn parse_port(line: &str) -> Option<u16> {
    line.trim()
        .strip_prefix("PORT ")?
        .trim()
        .parse()
        .ok()
        .filter(|p| *p > 0)
}

pub fn session_url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}/v1/session")
}

/// A running brain. Dropping it closes its stdin (it exits) and waits.
pub struct Brain {
    child: Child,
    pub port: u16,
    /// Its `brain: …` line (which binary, bundled or not).
    pub about: Option<String>,
}

impl Brain {
    pub fn url(&self) -> String {
        session_url(self.port)
    }

    /// Whether the process is still running.
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        for _ in 0..20 {
            if !self.alive() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start the brain and wait for its port. On failure the error holds the
/// brain's last stderr lines (a bad provider, a missing key).
pub fn start(exe: &Path, args: &[String], env: &[(String, String)], timeout: Duration) -> Result<Brain, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    let stdout = child.stdout.take().ok_or("no brain stdout")?;
    let mut stderr = child.stderr.take().ok_or("no brain stderr")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut port = None;
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if port.is_none() {
                port = parse_port(&line);
                if let Some(p) = port {
                    let _ = tx.send(Ok::<u16, String>(p));
                }
            } else if let Some(about) = line.strip_prefix("brain: ") {
                let _ = tx.send(Err(about.to_string()));
            }
        }
    });
    let err_lines = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let fail = |mut child: Child, why: String| {
        let _ = child.kill();
        let _ = child.wait();
        let tail: Vec<String> = err_lines
            .join()
            .unwrap_or_default()
            .lines()
            .rev()
            .take(3)
            .map(str::to_string)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if tail.is_empty() {
            why
        } else {
            format!("{why}: {}", tail.join(" / "))
        }
    };
    match rx.recv_timeout(timeout) {
        Ok(Ok(port)) => {
            // The `brain:` line follows at once; don't wait long for it.
            let about = match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Err(a)) => Some(a),
                _ => None,
            };
            Ok(Brain { child, port, about })
        }
        Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
            // stdout closed before a port: the brain exited.
            let _ = child.wait();
            Err(fail(child, "the brain stopped at start".into()))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(fail(child, "the brain did not start in time".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Unix paths and PATH syntax: the app runs on macOS only.
    #[cfg(unix)]
    #[test]
    fn finds_the_bundled_brain_first() {
        let app = Path::new("/Applications/Freefall.app/Contents/MacOS");
        let home = Path::new("/tmp/home");
        let all = |_: &Path| true;
        assert_eq!(
            find(Some(app), Some(home), Some("/usr/local/bin"), &all).unwrap(),
            Path::new("/Applications/Freefall.app/Contents/Resources/brain/rustfall")
        );
        let only_path = |p: &Path| p.starts_with("/opt/bin");
        assert_eq!(
            find(Some(app), Some(home), Some("/usr/bin:/opt/bin"), &only_path).unwrap(),
            Path::new("/opt/bin/rustfall")
        );
        let installed = |p: &Path| p.starts_with("/tmp/home/.freefall");
        assert_eq!(
            find(None, Some(home), None, &installed).unwrap(),
            Path::new("/tmp/home/.freefall/bin/rustfall")
        );
        assert!(
            find(None, None, Some("relative/dir"), &all).is_none(),
            "never a relative path"
        );
    }

    #[test]
    fn arguments_and_ports() {
        let mut s = Settings {
            vendor: "vllm".into(),
            ..Default::default()
        };
        s.set_model("my/vl-model").unwrap();
        let args = serve_args(&s);
        assert_eq!(args[5..7], ["--provider".to_string(), "vllm:my/vl-model".to_string()]);
        assert!(args.contains(&"--exit-with-stdin".to_string()));
        assert_eq!(parse_port("PORT 51234"), Some(51234));
        assert_eq!(parse_port("PORT 0"), None);
        assert_eq!(parse_port("brain listening"), None);
        assert_eq!(session_url(9), "ws://127.0.0.1:9/v1/session");
    }

    #[cfg(unix)]
    #[test]
    fn starts_reads_the_port_and_reports_failures() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ff-app-brain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let good = script(
            "good",
            "[ \"$FF_TEST\" = yes ] || exit 3\necho 'PORT 4242'\necho 'brain: /x/rustfall (rustfall 0.2, not bundled)'\ncat >/dev/null",
        );
        let env = [("FF_TEST".to_string(), "yes".to_string())];
        let mut b = start(&good, &[], &env, Duration::from_secs(5)).unwrap();
        assert_eq!(b.port, 4242);
        assert_eq!(b.about.as_deref(), Some("/x/rustfall (rustfall 0.2, not bundled)"));
        assert!(b.alive());
        drop(b); // closes stdin: `cat` ends and the script exits
        let bad = script("bad", "echo 'error: provider spec needs a model' >&2\nexit 2");
        let e = start(&bad, &[], &[], Duration::from_secs(5)).err().unwrap();
        assert!(e.contains("stopped at start") && e.contains("needs a model"), "{e}");
        let slow = script("slow", "exec sleep 5");
        let e = start(&slow, &[], &[], Duration::from_millis(200)).err().unwrap();
        assert!(e.contains("did not start in time"), "{e}");
        assert!(start(&dir.join("missing"), &[], &[], Duration::from_secs(1)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
