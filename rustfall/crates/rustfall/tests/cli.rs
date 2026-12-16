//! The binary end to end against a scripted Ollama-style server on loopback.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

fn sse(chunks: &[&str]) -> String {
    let mut s: String = chunks
        .iter()
        .map(|c| format!("data: {}\n\n", serde_json::json!({"choices":[{"delta":{"content":c}}]})))
        .collect();
    s.push_str("data: [DONE]\n\n");
    s
}

/// Serves `replies` in order on 127.0.0.1; returns the port and the request bodies.
fn serve(replies: Vec<String>) -> (u16, Arc<Mutex<Vec<serde_json::Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    thread::spawn(move || {
        for reply in replies {
            let (mut sock, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            seen.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
            write!(
                sock,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    (port, bodies)
}

fn rustfall(home: &std::path::Path, port: u16, args: &[&str]) -> (bool, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustfall"));
    // A clean environment, so no real config or key leaks in, except what
    // the OS needs: Windows sockets fail without SystemRoot.
    cmd.env_clear();
    for keep in ["SYSTEMROOT", "WINDIR", "PATH", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    let out = cmd
        .args(args)
        .env("HOME", home)
        .env("FREEFALL_OLLAMA_BASE_URL", format!("http://127.0.0.1:{port}/v1"))
        .current_dir(home)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn dry_run_with_a_local_model_over_two_turns() {
    let (port, bodies) = serve(vec![
        sse(&[
            "Sure! Here is the plan:\n",
            "press cmd+",
            "space\ntype \"System Settings\"\n",
        ]),
        sse(&["press return\n", "done \"opened System Settings\"\n"]),
    ]);
    let home = tempfile::tempdir().unwrap();
    let shot = home.path().join("shot.png");
    std::fs::write(&shot, include_bytes!("fixtures/shot.png")).unwrap();
    let (ok, out) = rustfall(
        home.path(),
        port,
        &[
            "run",
            "--provider",
            "ollama:qwen2.5vl:7b",
            "--frame",
            shot.to_str().unwrap(),
            "--text",
            "打开系统设置",
            "--platform",
            "macos",
        ],
    );
    assert!(ok, "{out}");
    assert!(
        out.contains("would ask: press cmd+space  (the focused element is unknown)"),
        "{out}"
    );
    assert!(out.contains("(prose): Sure! Here is the plan:"), "{out}");
    assert!(
        out.contains("result: done after 2 turn(s), 4 command(s): opened System Settings"),
        "{out}"
    );
    let bodies = bodies.lock().unwrap();
    let ctx2 = bodies[1]["messages"][1]["content"][1]["text"].as_str().unwrap();
    assert!(
        ctx2.contains("Confirmed commands: press cmd+space; type \"System Settings\""),
        "{ctx2}"
    );
    assert!(ctx2.starts_with("Task: 打开系统设置"));
    assert_eq!(bodies[0]["think"], false);
}

#[test]
fn run_without_a_frame_says_why() {
    let home = tempfile::tempdir().unwrap();
    let (ok, out) = rustfall(home.path(), 9, &["run", "--provider", "ollama:x", "--text", "hi"]);
    assert!(!ok);
    assert!(out.contains("--frame PATH is required"), "{out}");
}

#[test]
fn doctor_offline_reads_custom_providers() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/freefall");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.toml"),
        "provider = \"box:llava\"\n[providers.box]\nbase_url = \"http://127.0.0.1:8080/v1\"\nvision = false\n",
    )
    .unwrap();
    let (ok, out) = rustfall(home.path(), 9, &["doctor", "--offline"]);
    assert!(ok, "{out}");
    assert!(out.contains("provider: box:llava (openai-chat)"), "{out}");
    assert!(out.contains("key: none (local server)"), "{out}");
    let (_, out) = rustfall(home.path(), 9, &["providers"]);
    assert!(out.contains("box") && out.contains("config"), "{out}");
}

#[test]
fn serve_prints_its_port_answers_sessions_and_exits_with_stdin() {
    use std::io::{BufRead, BufReader, Read, Write};
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustfall"));
    cmd.env_clear();
    for keep in ["SYSTEMROOT", "WINDIR", "PATH", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    let mut child = cmd
        .args([
            "serve",
            "--port",
            "0",
            "--provider",
            "fake:demo",
            "--decider",
            "fake",
            "--exit-with-stdin",
        ])
        .env("HOME", home.path())
        .current_dir(home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    // The reader is gone now, as in the client tests: later lines must not end the brain.
    let port: u16 = line.trim().strip_prefix("PORT ").expect(&line).parse().unwrap();
    let mut tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        tcp,
        "GET /v1/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )
    .unwrap();
    let mut head = [0u8; 12];
    tcp.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"HTTP/1.1 101");
    drop(tcp);
    drop(child.stdin.take());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "serve kept running after stdin closed"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
