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

#[test]
fn notes_add_list_remove_and_json() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    let cfg = home.path().join("cfg.toml");
    std::fs::write(&cfg, format!("data_dir = '{}'\n", data.display())).unwrap();
    let cfg = cfg.to_str().unwrap();
    let run = |args: &[&str]| rustfall(home.path(), 1, &[&["--config", cfg, "notes"], args].concat());
    let (ok, out) = run(&["add", "Mail", "Sign emails with 'Best, Sam'"]);
    assert!(ok && out.contains("Mail: 1 of 5 notes"), "{out}");
    let (ok, out) = run(&["add", "mail.app", "two\nlines"]);
    assert!(!ok && out.contains("error: a note is one line of plain text"), "{out}");
    let (ok, out) = run(&[]);
    assert!(
        ok && out.contains("Mail:\n  - Sign emails with 'Best, Sam'\n(up to 10 apps"),
        "{out}"
    );
    let (ok, out) = run(&["--json", "add", "Café", "Bonjour"]);
    assert!(ok, "{out}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["app"], "Café");
    assert_eq!(v["apps"]["Mail"][0], "Sign emails with 'Best, Sam'");
    assert!(out.is_ascii(), "the app reads ASCII JSON: {out}");
    let (ok, out) = run(&["--json", "remove", "Nope"]);
    assert!(!ok && out.contains("\"error\": \"no notes for Nope\""), "{out}");
    let (ok, out) = run(&["remove", "MAIL"]);
    assert!(ok && out.contains("removed the notes for Mail"), "{out}");
    let (ok, out) = run(&["clear"]);
    assert!(ok && out.contains("removed all app notes"), "{out}");
    assert!(!data.join("app-notes.json").exists());
    // A broken config still answers the app with one JSON line.
    std::fs::write(home.path().join("bad.toml"), "data_dir = 3\n").unwrap();
    let bad = home.path().join("bad.toml");
    let (ok, out) = rustfall(home.path(), 1, &["--config", bad.to_str().unwrap(), "notes", "--json"]);
    assert!(
        !ok && out.starts_with("{\"ok\": false, \"error\": \"The brain's config file has an error"),
        "{out}"
    );
}

#[test]
fn notes_speak_the_chosen_language() {
    let home = tempfile::tempdir().unwrap();
    let cfg = home.path().join("cfg.toml");
    std::fs::write(&cfg, "ui_language = 'zh'\n").unwrap();
    let cfg = cfg.to_str().unwrap();
    let (ok, out) = rustfall(home.path(), 1, &["--config", cfg, "notes", "add", "Mail", "Hi"]);
    assert!(ok && out.contains("Mail：1 条备注（最多 5 条）"), "{out}");
    let (ok, out) = rustfall(home.path(), 1, &["--config", cfg, "notes", "add", "Mail", "two\nlines"]);
    assert!(!ok && out.contains("错误：一条备注只能是一行纯文字"), "{out}");
    // --lang beats the setting; JSON for the app stays English and ASCII.
    let (ok, out) = rustfall(
        home.path(),
        1,
        &["--config", cfg, "--lang", "en", "notes", "remove", "Mail"],
    );
    assert!(ok && out.contains("removed the notes for Mail"), "{out}");
    let (ok, out) = rustfall(home.path(), 1, &["--config", cfg, "notes", "--json", "remove", "Nope"]);
    assert!(!ok && out.contains("\"error\": \"no notes for Nope\""), "{out}");
    let (ok, out) = rustfall(home.path(), 1, &["--lang", "klingon", "notes"]);
    assert!(!ok && out.contains("use en or zh"), "{out}");
}

#[test]
fn mcp_without_a_brain_says_so() {
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rustfall"))
        .arg("mcp")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("FREEFALL_PORT", "1")
        .current_dir(home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"freefall_tasks"}}}}"#
    )
    .unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["result"]["isError"], true);
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("Error executing tool freefall_tasks: no Freefall brain is running on port 1"),
        "{text}"
    );
    assert!(
        !home.path().join(".freefall").exists(),
        "a client never creates the data folder"
    );
}

#[test]
fn speech_model_lines_for_the_app() {
    let home = tempfile::tempdir().unwrap();
    let models = home.path().join("models");
    // status and install only look for the file; nothing loads it here.
    let runtime = home.path().join("libonnxruntime-stand-in");
    std::fs::write(&runtime, b"").unwrap();
    let m = |args: &[&str], with_runtime: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustfall"));
        cmd.env_clear();
        for keep in ["SYSTEMROOT", "WINDIR", "PATH", "TEMP", "TMP"] {
            if let Some(v) = std::env::var_os(keep) {
                cmd.env(keep, v);
            }
        }
        if with_runtime {
            cmd.env("FREEFALL_ONNXRUNTIME", &runtime);
        }
        let out = cmd
            .args(args)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("FREEFALL_MODELS_DIR", &models)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    let (ok, out, err) = m(&["speech-model", "status"], true);
    assert!(ok, "{err}");
    assert_eq!(
        out,
        "parakeet:v3 missing\ncanary:180m-flash missing\nwhisper:small missing\nwhisper:turbo missing\n"
    );
    // Sizes are what status checks: sparse files of the right length.
    let folder = models.join("whisper-small-quantized");
    std::fs::create_dir_all(&folder).unwrap();
    for (name, size) in [
        ("config.json", 2227),
        ("vocab.json", 1036584),
        ("added_tokens.json", 34604),
        ("encoder_model_quantized.onnx", 92326160),
        ("decoder_model_merged_quantized.onnx", 156750845),
    ] {
        std::fs::File::create(folder.join(name)).unwrap().set_len(size).unwrap();
    }
    let (_, out, _) = m(&["speech-model", "status"], true);
    assert!(out.contains("\nwhisper:small ready\n"), "{out}");
    // Without ONNX Runtime nothing can run, so every model is offered again,
    // and nothing is downloaded.
    let (ok, out, err) = m(&["speech-model", "status"], false);
    assert!(
        ok && out.starts_with("needs-runtime\n") && out.contains("whisper:small missing"),
        "{out}"
    );
    assert!(err.contains("ONNX Runtime"), "{err}");
    let (ok, out, _) = m(&["speech-model", "install", "whisper:turbo"], false);
    assert!(
        !ok && out.starts_with("error On-device speech needs ONNX Runtime"),
        "{out}"
    );
    let (ok, out, _) = m(&["speech-model", "remove", "whisper:small"], false);
    assert!(ok && out == "missing\n" && !folder.exists(), "{out}");
    let (ok, out, _) = m(&["speech-model", "remove", "whisper:small"], false);
    assert!(ok && out == "missing\n", "{out}");
    // An unusable folder: the reason, in the chosen language, after "error ".
    std::fs::remove_dir(&models).unwrap();
    std::fs::write(&models, b"occupied").unwrap();
    let (ok, out, _) = m(&["--lang", "zh", "speech-model", "install", "whisper:small"], true);
    assert!(!ok && out.starts_with("error 无法创建语音模型文件夹："), "{out}");
    let (ok, _, err) = m(&["speech-model", "install", "parakeet:v9"], true);
    assert!(!ok && err.contains("parakeet:v3"), "{err}");
}
