//! `chatgpt:` (the user's own Codex CLI in app-server mode) and the agent
//! account check, against tests/codex_stub.py from the Python brain: a real
//! child process speaking the app-server protocol, no model, no network.
//! Ported from tests/test_chatgpt_provider.py and tests/test_accounts.py.
//! Unix only: no Codex is trusted on Windows yet.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use rustfall_config::Config;
use rustfall_llm::accounts::{self, State};
use rustfall_llm::chatgpt::launch::{self, Login, Runner};
use rustfall_llm::chatgpt::trust::{self, Ran};
use rustfall_llm::chatgpt::{self, ChatGptProvider};
use rustfall_llm::{Frame, Message, Provider, Request, StreamEvent};
use serde_json::{Value, json};

fn stub() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/codex_stub.py")
}

fn python() -> Option<PathBuf> {
    std::env::var("PATH")
        .ok()?
        .split(':')
        .map(|d| Path::new(d).join("python3"))
        .find(|p| p.is_file())
}

/// A fake `codex` that runs the stub; its settings travel in a file the
/// wrapper loads, since Codex gets a trimmed environment.
struct Codex {
    _dir: tempfile::TempDir,
    home: PathBuf,
    exe: PathBuf,
    settings: PathBuf,
    log: PathBuf,
}

impl Codex {
    fn new() -> Option<Codex> {
        let Some(py) = python() else {
            eprintln!("skipped: no python3 on PATH");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let exe = home.join("bin/codex");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let settings = home.join("stub-settings.json");
        let log = home.join("codex.jsonl");
        std::fs::write(
            &exe,
            format!(
                "#!{}\nimport json, os, runpy\nos.environ.update(json.load(open({:?}, encoding='utf-8')))\n\
                 runpy.run_path({:?}, run_name='__main__')\n",
                py.display(),
                settings.display().to_string(),
                stub().canonicalize().unwrap().display().to_string(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let c = Codex {
            _dir: dir,
            home,
            exe,
            settings,
            log,
        };
        c.mode("lines");
        Some(c)
    }

    fn mode(&self, mode: &str) {
        self.settings_with(json!({"CODEX_STUB_MODE": mode}));
    }

    fn settings_with(&self, extra: Value) {
        let mut s = json!({"CODEX_STUB_LOG": self.log.to_string_lossy()});
        for (k, v) in extra.as_object().unwrap() {
            s[k] = v.clone();
        }
        std::fs::write(&self.settings, s.to_string()).unwrap();
    }

    fn entries(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn exe(&self) -> String {
        self.exe.to_string_lossy().into_owned()
    }

    fn env(&self) -> BTreeMap<String, String> {
        [
            ("HOME", self.home.to_string_lossy().into_owned()),
            ("PATH", "/usr/bin:/bin".into()),
            ("OPENAI_API_KEY", "sk-test-not-for-codex".into()),
            ("LC_ALL", "C".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    fn cfg(&self) -> Config {
        Config {
            provider: "chatgpt:".into(),
            codex_bin: self.exe(),
            data_dir: self.home.join("data").to_string_lossy().into_owned(),
            ..Config::default()
        }
    }

    fn provider(&self) -> ChatGptProvider {
        ChatGptProvider::new("", &self.cfg(), &self.env())
    }
}

fn request() -> Request {
    Request {
        messages: vec![
            Message::system("SYSTEM PROMPT"),
            Message::user("Task: open a new Safari tab"),
        ],
        images: vec![Frame::solid(64, 40, [255, 0, 0])],
        max_tokens: 800,
    }
}

/// The text a stream yields, or its error.
async fn collect(p: &dyn Provider) -> Result<String, String> {
    let mut s = p.stream(request());
    let mut out = String::new();
    while let Some(ev) = s.next().await {
        match ev {
            Ok(StreamEvent::Text(t)) => out.push_str(&t),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(out)
}

fn make_exe(path: &Path, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

// ------------------------------------------------------------ finding

#[test]
fn finds_only_trusted_absolute_codex() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let env: BTreeMap<String, String> = [("PATH".to_string(), String::new())].into();
    // Nothing installed in the fake home's folders.
    assert_eq!(
        trust::find_codex(&home.join("nope").to_string_lossy(), &env, &home),
        None
    );
    // An explicit path must be absolute.
    make_exe(&home.join("bin/codex"), 0o755);
    assert_eq!(trust::find_codex("bin/codex", &env, &home), None);
    let abs = home.join("bin/codex").to_string_lossy().into_owned();
    assert_eq!(trust::find_codex(&abs, &env, &home), Some(abs.clone()));
    // ~ is the home folder.
    assert_eq!(trust::find_codex("~/bin/codex", &env, &home), Some(abs.clone()));
    // FREEFALL_CODEX_BIN when the config has none.
    let with: BTreeMap<String, String> = [("FREEFALL_CODEX_BIN".to_string(), abs.clone())].into();
    assert_eq!(trust::find_codex("", &with, &home), Some(abs));
    // Not executable: refused.
    make_exe(&home.join("plain/codex"), 0o644);
    assert_eq!(
        trust::find_codex(&home.join("plain/codex").to_string_lossy(), &env, &home),
        None
    );
}

#[test]
fn a_codex_others_can_replace_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    // World-writable file.
    let f = home.join("a/codex");
    make_exe(&f, 0o757);
    assert_eq!(trust::trusted_executable(&f), None);
    // World-writable folder.
    let g = home.join("b/codex");
    make_exe(&g, 0o755);
    std::fs::set_permissions(g.parent().unwrap(), std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(trust::trusted_executable(&g), None);
    // A symlink to a world-writable target.
    let h = home.join("c/codex");
    std::fs::create_dir_all(h.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&f, &h).unwrap();
    assert_eq!(trust::trusted_executable(&h), None);
    // Group-writable by an untrusted group is refused unless the group is
    // wheel/admin; this user's own group is neither (on CI).
    let k = home.join("d/codex");
    make_exe(&k, 0o775);
    let gid = std::fs::metadata(&k)
        .map(|m| std::os::unix::fs::MetadataExt::gid(&m))
        .unwrap();
    assert_eq!(trust::trusted_executable(&k).is_some(), gid == 0 || gid == 80);
}

#[test]
fn path_search_skips_relative_empty_and_current_entries_and_prefers_usual_folders() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    make_exe(&home.join("onpath/codex"), 0o755);
    make_exe(&home.join(".local/bin/codex"), 0o755);
    let env: BTreeMap<String, String> = [(
        "PATH".to_string(),
        format!(":relative:.:{}", home.join("onpath").display()),
    )]
    .into();
    assert_eq!(
        trust::path_dirs(&env),
        vec![home.join("onpath").to_string_lossy().into_owned()]
    );
    // The usual install folders come first.
    assert_eq!(
        trust::find_codex("", &env, &home),
        Some(home.join(".local/bin/codex").to_string_lossy().into_owned())
    );
}

#[test]
fn codex_gets_a_trimmed_environment() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    make_exe(&home.join("bin/codex"), 0o755);
    let env: BTreeMap<String, String> = [
        ("HOME", home.to_string_lossy().into_owned()),
        ("OPENAI_API_KEY", "sk-x".into()),
        ("ANTHROPIC_API_KEY", "sk-y".into()),
        ("LC_CTYPE", "UTF-8".into()),
        ("HTTPS_PROXY", "http://proxy.example.com:3128".into()),
        ("PATH", "/somewhere/else".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let child = trust::child_env(&home.join("bin/codex").to_string_lossy(), &env, &home);
    let keys: Vec<&str> = child.keys().map(String::as_str).collect();
    assert_eq!(keys, ["HOME", "HTTPS_PROXY", "LC_CTYPE", "PATH"]);
    let path = &child["PATH"];
    assert!(
        path.starts_with(&home.join("bin").to_string_lossy().into_owned()),
        "{path}"
    );
    assert!(!path.contains("/somewhere/else"), "{path}");
}

// ------------------------------------------------------------ sign-in and launch

#[test]
fn login_status_is_a_category_never_the_output() {
    let ran = |code, out: &str| Ran {
        code,
        stdout: out.into(),
        stderr: String::new(),
    };
    for (r, want) in [
        (Some(ran(0, "Logged in using ChatGPT")), Login::ChatGpt),
        (Some(ran(0, "Logged in using an API key - sk-***")), Login::ApiKey),
        (Some(ran(1, "")), Login::SignedOut),
        (Some(ran(0, "Not logged in")), Login::SignedOut),
        (Some(ran(0, "something else")), Login::Unknown),
        (None, Login::Unknown),
    ] {
        assert_eq!(Login::classify(r.as_ref()), want, "{r:?}");
    }
}

#[tokio::test]
async fn launch_argv_turns_off_tools_and_mcp_servers() {
    let Some(c) = Codex::new() else { return };
    let env = trust::child_env(&c.exe(), &c.env(), &c.home);
    let runner = Runner {
        env: &env,
        home: &c.home,
    };
    assert_eq!(launch::login_status(&c.exe(), &runner).await, Login::ChatGpt);
    let argv = launch::launch_argv(&c.exe(), &runner).await.unwrap();
    assert_eq!(argv[..2], [c.exe(), "app-server".to_string()]);
    let joined = argv.join(" ");
    for f in [
        "shell_tool",
        "unified_exec",
        "apps",
        "plugins",
        "web_search_request",
        "view_image",
        "multi_agent",
        "image_generation",
    ] {
        assert!(joined.contains(&format!("--disable {f} ")), "{f}: {joined}");
    }
    // fast_mode is not ours to turn off; unknown names are never passed.
    assert!(
        !joined.contains("fast_mode") && !joined.contains("computer_use"),
        "{joined}"
    );
    assert!(joined.contains("-c web_search=\"disabled\""), "{joined}");
    // Every server in the config, also one already off; the plugin's server
    // is gone once plugins are off.
    assert_eq!(
        launch::disabled_mcp_servers(&argv).into_iter().collect::<Vec<_>>(),
        ["already-off", "demo-server"]
    );
    // The list was read with the same --disable flags.
    let mcp = c
        .entries()
        .into_iter()
        .find(|e| e["argv"].as_array().is_some_and(|a| a.iter().any(|x| x == "mcp")))
        .unwrap();
    assert!(mcp["argv"].to_string().contains("\"--disable\",\"plugins\""), "{mcp}");
    // The CLI ran from the home folder with no API key.
    for e in c.entries().iter().filter(|e| e.get("argv").is_some()) {
        assert_eq!(e["cwd"].as_str().unwrap(), c.home.to_string_lossy());
        assert!(!e["env"].to_string().contains("OPENAI_API_KEY"), "{e}");
    }
}

#[tokio::test]
async fn a_codex_that_cannot_be_locked_down_is_refused() {
    let Some(c) = Codex::new() else { return };
    let env = trust::child_env(&c.exe(), &c.env(), &c.home);
    let runner = Runner {
        env: &env,
        home: &c.home,
    };
    c.mode("no-shell-feature");
    let e = launch::launch_argv(&c.exe(), &runner).await.unwrap_err().to_string();
    assert!(e.contains("cannot turn off shell_tool"), "{e}");
    for mode in ["mcp-list-fails", "mcp-list-garbage"] {
        c.mode(mode);
        let e = launch::launch_argv(&c.exe(), &runner).await.unwrap_err().to_string();
        assert_eq!(e, launch::MCP_LIST_FAILED, "{mode}");
    }
}

#[test]
fn mcp_names_are_all_or_nothing() {
    assert_eq!(
        launch::mcp_names(r#"[{"name":"a"},{"name":"b-2"}]"#),
        Some(vec!["a".into(), "b-2".into()])
    );
    for bad in [
        r#"[{"name":"a"},{"nom":"b"}]"#,
        r#"[{"name":""}]"#,
        r#"{"name":"a"}"#,
        "nope",
        r#"[1]"#,
    ] {
        assert_eq!(launch::mcp_names(bad), None, "{bad}");
    }
    let features = ["shell_tool".to_string()].into();
    let e = launch::build_argv("/c", &features, Some(vec!["has space".into()]))
        .unwrap_err()
        .to_string();
    assert!(e.contains("'has space'") && e.contains("config.toml"), "{e}");
}

// ------------------------------------------------------------ input

#[test]
fn tool_lines_are_cleaned_and_capped() {
    assert_eq!(
        chatgpt::split_lines(&json!({"lines": ["press cmd+t", "  ", "a\r\nb", 5, "c\n\nd"]})),
        ["press cmd+t", "a", "b", "c", "d"]
    );
    assert_eq!(chatgpt::split_lines(&json!("one")), ["one"]);
    assert_eq!(chatgpt::split_lines(&json!({"lines": "x\ny"})), ["x", "y"]);
    assert!(chatgpt::split_lines(&json!(7)).is_empty());
    let many: Vec<String> = (0..40).map(|i| format!("l{i}")).collect();
    assert_eq!(chatgpt::split_lines(&json!(many)).len(), chatgpt::MAX_LINES_PER_CALL);
    let long = "x".repeat(5000);
    assert_eq!(chatgpt::split_lines(&json!([long]))[0].len(), chatgpt::MAX_LINE_CHARS);
}

#[test]
fn input_keeps_images_in_memory_and_prompt_in_instructions() {
    let frame = Frame::solid(8, 8, [0, 0, 0]);
    let (instructions, items) = chatgpt::build_input(&request().messages, std::slice::from_ref(&frame));
    assert!(instructions.starts_with("You are running inside Freefall through the Codex CLI."));
    assert!(instructions.ends_with("\n\nSYSTEM PROMPT"));
    assert_eq!(items[0], json!({"type": "image", "url": frame.data_url()}));
    assert_eq!(
        items[1],
        json!({"type": "text", "text": "Task: open a new Safari tab", "text_elements": []})
    );
    let msgs = vec![Message::user("a"), Message::assistant("b")];
    let (_, items) = chatgpt::build_input(&msgs, &[]);
    assert_eq!(items[0]["text"], "[user]\na\n\n[assistant]\nb");
    let (_, items) = chatgpt::build_input(&[], &[]);
    assert_eq!(items[0]["text"], "Look at the screen and choose the next commands.");
}

// ------------------------------------------------------------ whole turns

#[tokio::test]
async fn tool_call_lines_stream_out_locked_down_on_the_wire() {
    let Some(c) = Codex::new() else { return };
    let p = c.provider();
    assert_eq!(p.name(), "chatgpt:default");
    assert_eq!(
        collect(&p).await.unwrap(),
        "press cmd+t\ndone \"opened a new Safari tab\"\n"
    );
    let sent: Vec<Value> = c.entries().into_iter().filter_map(|e| e.get("in").cloned()).collect();
    let thread = sent.iter().find(|m| m["method"] == "thread/start").unwrap();
    let params = &thread["params"];
    assert_eq!(params["sandbox"], "read-only");
    assert_eq!(params["approvalPolicy"], "never");
    assert_eq!(params["ephemeral"], true);
    assert_eq!(params["dynamicTools"][0]["name"], "freefall_commands");
    assert_eq!(
        params["cwd"],
        c.home.join("data/chatgpt-workdir").to_string_lossy().as_ref()
    );
    assert!(params.get("model").is_none());
    let turn = sent.iter().find(|m| m["method"] == "turn/start").unwrap();
    assert_eq!(turn["params"]["effort"], "low");
    assert!(
        turn["params"]["input"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/")
    );
    // Codex got an answer to its tool call.
    let answer = sent
        .iter()
        .find(|m| m.get("result").is_some_and(|r| r.get("success").is_some()))
        .unwrap();
    assert!(
        answer["result"]["contentItems"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("Freefall received 2 line(s).")
    );
    // The work folder is private.
    let mode = std::fs::metadata(c.home.join("data/chatgpt-workdir"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[tokio::test]
async fn one_codex_process_serves_many_turns_and_warm_starts_it() {
    let Some(c) = Codex::new() else { return };
    c.settings_with(json!({"CODEX_STUB_LINES": "[[\"press cmd+t\"], [\"done \\\"second\\\"\"]]"}));
    let p = c.provider();
    p.warm().await.unwrap();
    let starts = |c: &Codex| {
        c.entries()
            .iter()
            .filter(|e| {
                e["argv"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x == "app-server"))
            })
            .count()
    };
    assert_eq!(starts(&c), 1);
    // No thread before the first request.
    assert!(!c.entries().iter().any(|e| e["in"]["method"] == "thread/start"));
    assert_eq!(collect(&p).await.unwrap(), "press cmd+t\n");
    // A new provider for the same Codex shares the app-server.
    assert_eq!(collect(&c.provider()).await.unwrap(), "done \"second\"\n");
    assert_eq!(starts(&c), 1);
}

#[tokio::test]
async fn signed_out_codex_fails_with_the_sign_in_hint() {
    let Some(c) = Codex::new() else { return };
    c.mode("signed-out");
    let e = collect(&c.provider()).await.unwrap_err();
    assert_eq!(e, format!("the Codex CLI is not signed in. {}", chatgpt::SIGN_IN_HINT));
}

#[tokio::test]
async fn a_shell_attempt_fails_closed_and_interrupts_codex() {
    let Some(c) = Codex::new() else { return };
    c.mode("shell");
    let e = collect(&c.provider()).await.unwrap_err();
    assert_eq!(
        e,
        "Codex started a commandExecution step, which Freefall does not allow; the step was stopped"
    );
    let interrupted = async {
        loop {
            if c.entries().iter().any(|e| e["in"]["method"] == "turn/interrupt") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), interrupted)
        .await
        .unwrap();
}

#[tokio::test]
async fn lines_written_as_text_still_go_to_the_parser() {
    let Some(c) = Codex::new() else { return };
    c.mode("text");
    assert_eq!(
        collect(&c.provider()).await.unwrap(),
        "press cmd+t\ndone \"typed as text\"\n"
    );
}

#[tokio::test]
async fn a_hung_turn_times_out_and_is_interrupted() {
    let Some(c) = Codex::new() else { return };
    c.mode("hang");
    let p = ChatGptProvider::with_turn_timeout("", &c.cfg(), &c.env(), Duration::from_millis(400));
    let e = collect(&p).await.unwrap_err();
    assert_eq!(e, "the Codex turn took longer than 0 s");
    let interrupted = async {
        loop {
            if c.entries().iter().any(|e| e["in"]["method"] == "turn/interrupt") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), interrupted)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_app_server_must_prove_no_mcp_server_is_on() {
    let Some(c) = Codex::new() else { return };
    c.mode("mcp-still-on");
    let e = collect(&c.provider()).await.unwrap_err();
    assert!(e.starts_with("the Codex MCP server 'plugin-server' is still on"), "{e}");
    c.mode("mcp-status-unsupported");
    let e = collect(&c.provider()).await.unwrap_err();
    assert!(
        e.starts_with("could not confirm that Codex MCP servers are off (Codex mcpServerStatus/list failed"),
        "{e}"
    );
}

#[tokio::test]
async fn missing_cli_fails_with_plain_words() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        codex_bin: dir.path().join("none/codex").to_string_lossy().into_owned(),
        ..Config::default()
    };
    let p = ChatGptProvider::new("gpt-6", &cfg, &BTreeMap::new());
    assert_eq!(p.name(), "chatgpt:gpt-6");
    assert_eq!(collect(&p).await.unwrap_err(), chatgpt::INSTALL_HINT);
    // Errors the app shows have a Chinese text.
    use rustfall_config::i18n::Lang;
    for en in [
        chatgpt::INSTALL_HINT.to_string(),
        format!("the Codex CLI is not signed in. {}", chatgpt::SIGN_IN_HINT),
        "the Codex turn took longer than 90 s".into(),
    ] {
        assert_ne!(Lang::Zh.tr(&en), en);
    }
}

// ------------------------------------------------------------ doctor

#[tokio::test]
async fn doctor_reports_presence_and_sign_in_without_tokens() {
    let Some(c) = Codex::new() else { return };
    c.mode("api-key");
    let (line, fix) = chatgpt::plan_check(&c.cfg(), &c.env()).await;
    assert_eq!(
        line,
        format!(
            "Codex CLI at {}, signed in with an API key (not a ChatGPT plan); selected",
            c.exe()
        )
    );
    assert!(!line.contains("sk-"));
    assert_eq!(fix, None);
    c.mode("signed-out");
    let (_, fix) = chatgpt::plan_check(&c.cfg(), &c.env()).await;
    assert_eq!(
        fix.unwrap(),
        format!(
            "The ChatGPT plan is selected but the Codex CLI is not signed in. {}",
            chatgpt::SIGN_IN_HINT
        )
    );
    let other = Config {
        provider: "ollama:x".into(),
        ..c.cfg()
    };
    c.mode("lines");
    let (line, fix) = chatgpt::plan_check(&other, &c.env()).await;
    assert!(
        line.ends_with("signed in with ChatGPT; use it with --provider chatgpt:"),
        "{line}"
    );
    assert_eq!(fix, None);
}

#[tokio::test]
async fn agent_accounts_are_categories_only() {
    let Some(c) = Codex::new() else { return };
    // codex found in the home's usual folder; claude and agy missing.
    let local = c.home.join(".local/bin");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::copy(&c.exe, local.join("codex")).unwrap();
    let found = accounts::detect("", &c.env(), &c.home, accounts::TIMEOUT).await;
    let get = |id: &str| found.iter().find(|(i, _)| *i == id).unwrap().1;
    assert_eq!(get("codex"), State::SignedIn);
    // A real claude or agy in /usr/local/bin on a dev machine may answer.
    let lines = accounts::summary(&found);
    assert_eq!(
        lines[0],
        "ChatGPT (codex): signed in; use provider chatgpt: (no API key)"
    );
    assert!(lines[1].starts_with("Claude (claude): "));
    assert!(lines[2].starts_with("Antigravity (agy): "));
    c.mode("signed-out");
    let found = accounts::detect("", &c.env(), &c.home, accounts::TIMEOUT).await;
    assert_eq!(found[0], ("codex", State::SignedOut));
}

#[tokio::test]
async fn a_hanging_cli_times_out_and_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let exe = home.join(".local/bin/claude");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env: BTreeMap<String, String> = [("HOME".to_string(), home.to_string_lossy().into_owned())].into();
    let t = std::time::Instant::now();
    let state = accounts::check(&accounts::CLIS[1], "", &env, &home, Duration::from_millis(300)).await;
    assert_eq!(state, State::TimedOut);
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn claude_status_is_read_from_its_json() {
    let claude = &accounts::CLIS[1];
    let ran = |code, out: &str| Ran {
        code,
        stdout: out.into(),
        stderr: String::new(),
    };
    for (r, want) in [
        (
            ran(0, "{\"loggedIn\": true, \"email\": \"a@example.com\"}"),
            State::SignedIn,
        ),
        (ran(0, "note\n{\"loggedIn\": false}\n"), State::SignedOut),
        (ran(0, "{\"loggedIn\": \"yes\"}"), State::Unknown),
        (ran(0, "no json"), State::Unknown),
        (ran(1, "{\"loggedIn\": true}"), State::SignedOut),
    ] {
        assert_eq!(accounts::classify(claude, &r), want, "{r:?}");
    }
}
