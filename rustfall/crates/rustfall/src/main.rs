//! `rustfall`: the Freefall brain in Rust, milestone M0.
//!
//! - `rustfall run --dry-run --provider ollama:qwen2.5vl:7b --frame shot.png --text "open settings"`
//! - `rustfall models --provider ollama`
//! - `rustfall providers`
//! - `rustfall doctor --provider lmstudio:google/gemma-4-12b`
//! - `rustfall serve --provider ollama:qwen2.5vl:7b` (app sessions on ws://127.0.0.1:8765/v1/session)
//!
//! Reads the same config as the Python brain (~/.config/freefall/config.toml,
//! ./freefall.toml, FREEFALL_* and key env vars).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

mod bench;
mod mcp;
mod notes;
mod replay;
mod speech;

use clap::{Parser, Subcommand};
use rustfall_brain::commands::{MUTATING, describe_command};
use rustfall_brain::dryrun::{self, DryRunOptions, Event, Status};
use rustfall_brain::prompt::{Platform, normalize_language};
use rustfall_brain::safety::gate::Action;
use rustfall_config::i18n::Lang;
use rustfall_config::{Config, Env, ProcessEnv, load_config, split_spec};
use rustfall_llm::registry::{VENDORS, resolve_vendor};
use rustfall_llm::{Frame, Provider, catalog, get_provider};

#[derive(Parser)]
#[command(
    name = "rustfall",
    version,
    about = "Freefall's brain in Rust (milestone M0: dry-run planning, model checks)"
)]
struct Cli {
    /// Config file to read instead of ~/.config/freefall/config.toml and ./freefall.toml.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Language of the output: en or zh (default: config `ui_language`, else the system locale).
    #[arg(long, global = true, value_parser = parse_lang)]
    lang: Option<Lang>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Plan a task on a screenshot and print the commands. Nothing is executed.
    Run {
        /// vendor:model, e.g. ollama:qwen2.5vl:7b, lmstudio:<model>, mybox:<model> (default: config `provider`).
        #[arg(long)]
        provider: Option<String>,
        /// The task, as the user would say it.
        #[arg(long)]
        text: String,
        /// A PNG or JPEG screenshot to plan on. Optional with the fake provider.
        #[arg(long)]
        frame: Option<PathBuf>,
        /// Plan only (the only mode in M0; kept for parity with `freefall run`).
        #[arg(long, default_value_t = true)]
        dry_run: bool,
        /// Act on the screen. Not available in Rustfall yet.
        #[arg(long)]
        live: bool,
        /// The OS the plan is for: macos, windows or linux (default: this OS).
        #[arg(long)]
        platform: Option<String>,
        /// The user's language as an ISO 639-1 code (es, zh, pt-BR).
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        max_turns: Option<u32>,
        #[arg(long)]
        max_tokens: Option<u32>,
    },
    /// List the models a provider actually has (Ollama also says which read images).
    /// For openrouter and vercel: their public catalog, no key sent, cached 24 h.
    Models {
        /// A vendor (ollama, lmstudio, openrouter, vercel, a [providers.NAME] name) or a vendor:model spec.
        #[arg(long)]
        provider: Option<String>,
        /// Only models that take images (openrouter, vercel).
        #[arg(long)]
        vision: bool,
        /// Only models that call tools (openrouter, vercel).
        #[arg(long)]
        tools: bool,
        /// Machine-readable output, for the app's model picker (openrouter, vercel).
        #[arg(long)]
        json: bool,
        /// Fetch now instead of using the cache (openrouter, vercel).
        #[arg(long)]
        refresh: bool,
    },
    /// List every provider: built in and from [providers.NAME] in config.
    Providers,
    /// Check config, keys and the model: does it answer, does it read images, how fast.
    Doctor {
        #[arg(long)]
        provider: Option<String>,
        /// Only check config and keys; send nothing.
        #[arg(long)]
        offline: bool,
    },
    /// Listen for app sessions (protocol v1 over WebSocket), like `freefall serve`.
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// 0 picks a free port; the first line printed is `PORT <n>`.
        #[arg(long, default_value_t = 8765)]
        port: u16,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        decider: Option<String>,
        #[arg(long)]
        stt: Option<String>,
        /// The spoken language as an ISO 639-1 code (es, zh); default: detect.
        #[arg(long, value_name = "CODE")]
        stt_language: Option<String>,
        /// Pointer lane for `point` lines: dexter or dexter:ws://host:port/ws.
        #[arg(long)]
        pointer: Option<String>,
        /// Exit when standard input closes (for an app or a test that started
        /// this brain; FREEFALL_EXIT_WITH_APP=1 does the same).
        #[arg(long)]
        exit_with_stdin: bool,
        /// Write a JSONL timing log per app session here (local only).
        #[arg(long)]
        runs_dir: Option<String>,
    },
    /// Print a recorded run (JSONL) with its timing table.
    Replay {
        /// Run file, or a runs folder (its newest run).
        #[arg(default_value = "runs")]
        run: PathBuf,
    },
    /// Time a provider's answers, and the JPEG a screenshot becomes.
    Bench {
        /// capture, or live (needs the macOS app).
        #[arg(default_value = "capture", value_parser = ["capture", "live"])]
        target: String,
        #[arg(short, default_value_t = 10)]
        n: usize,
        /// A PNG or JPEG screenshot: time decoding, resizing and JPEG encoding.
        #[arg(long)]
        frame: Option<PathBuf>,
        /// Also ping this provider (vendor:model).
        #[arg(long)]
        provider: Option<String>,
        #[arg(long, default_value_t = 3)]
        provider_n: usize,
    },
    /// Per-app notes: instructions the model follows in one app only.
    Notes {
        /// One JSON object (Freefall.app reads it).
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        cmd: Option<notes::NotesCmd>,
    },
    /// Expose the running brain's tools to MCP clients over stdio, or over
    /// HTTP on 127.0.0.1 with --http (needs FREEFALL_MCP_TOKEN).
    Mcp {
        /// 127.0.0.1:PORT for streamable HTTP instead of stdio.
        #[arg(long, value_name = "127.0.0.1:8766")]
        http: Option<String>,
    },
    /// On-device speech to text: download, check or remove a model.
    #[command(name = "speech-model")]
    SpeechModel {
        action: speech::Action,
        /// Default: parakeet:v3.
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(speech::specs()))]
        model: Option<String>,
    },
    /// Check GitHub for a signed newer release, or download and verify it.
    Update {
        #[command(subcommand)]
        cmd: UpdateCmd,
    },
}

#[derive(clap::Args)]
struct UpdateOpts {
    /// Print one JSON object.
    #[arg(long)]
    json: bool,
    /// The installed version (default: this brain's).
    #[arg(long)]
    current: Option<String>,
    /// Default: this computer.
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(rustfall_update::PLATFORMS))]
    platform: Option<String>,
}

#[derive(Subcommand)]
enum UpdateCmd {
    /// Say whether a verified newer release exists (one GET).
    Check {
        #[command(flatten)]
        opts: UpdateOpts,
    },
    /// Download the installer and verify it; prints its path.
    Download {
        #[command(flatten)]
        opts: UpdateOpts,
        /// Folder for the verified file (created 0700).
        #[arg(long, value_name = "DIR")]
        to: PathBuf,
        /// JSON progress lines on stderr.
        #[arg(long)]
        progress: bool,
    },
}

/// `update check|download`: one JSON object (or a sentence) on stdout; exit
/// 0 for an answer (any status), 1 for a refusal or failure. Needs no config.
fn update(cmd: UpdateCmd) -> ExitCode {
    let (name, opts, to, progress) = match cmd {
        UpdateCmd::Check { opts } => ("check", opts, None, false),
        UpdateCmd::Download { opts, to, progress } => ("download", opts, Some(to), progress),
    };
    let args = rustfall_update::Args {
        cmd: name.into(),
        json: opts.json,
        current: opts.current,
        platform: opts.platform,
        to,
        progress,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let feed = rustfall_update::Feed::from_env(|k| std::env::var(k).ok());
    let out = rt.block_on(rustfall_update::run(&args, feed, env!("CARGO_PKG_VERSION")));
    println!("{}", rustfall_update::render(&out, args.json));
    if rustfall_update::failed(&out) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn parse_lang(s: &str) -> Result<Lang, String> {
    Lang::parse(s).ok_or_else(|| format!("{s:?} is not a language here: use en or zh"))
}

/// "error: ..." in the output language.
fn print_error(lang: Lang, e: &str) {
    eprintln!("{}{}", lang.pick("error: ", "错误："), lang.tr(e));
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Cmd::Update { cmd } = cli.cmd {
        return update(cmd);
    }
    if let Cmd::Replay { run } = &cli.cmd {
        // Needs no config, like Python's.
        let env = ProcessEnv;
        let lang = cli
            .lang
            .or_else(|| env.get("FREEFALL_UI_LANGUAGE").and_then(|l| Lang::parse(&l)))
            .or_else(|| Lang::from_locale(&env))
            .unwrap_or_default();
        let out = replay::replay(run, lang);
        for line in &out.stderr {
            eprintln!("{line}");
        }
        for line in &out.stdout {
            println!("{line}");
        }
        return ExitCode::from(out.code);
    }
    if let Cmd::SpeechModel { action, model } = cli.cmd {
        // Needs no config, like Python's: the app runs it with any config.
        let env = ProcessEnv;
        let lang = cli
            .lang
            .or_else(|| env.get("FREEFALL_UI_LANGUAGE").and_then(|l| Lang::parse(&l)))
            .or_else(|| Lang::from_locale(&env))
            .unwrap_or_default();
        return speech::run(action, model, &env, lang);
    }
    let env = ProcessEnv;
    let cwd = std::env::current_dir().ok();
    let (cfg, loaded) = match load_config(cli.config.as_deref(), cwd.as_deref(), &env) {
        Ok(v) => v,
        Err(e) => {
            if let Cmd::Notes { json: true, .. } = cli.cmd {
                return notes::config_error_json(&e);
            }
            let lang = cli.lang.or_else(|| Lang::from_locale(&env)).unwrap_or_default();
            print_error(lang, &e.to_string());
            return ExitCode::from(2);
        }
    };
    let lang = cli.lang.unwrap_or_else(|| cfg.ui_lang(&env));
    for w in &loaded.warnings {
        eprintln!("{w}");
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let result = rt.block_on(async {
        match cli.cmd {
            Cmd::Run {
                provider,
                text,
                frame,
                dry_run: _,
                live,
                platform,
                language,
                max_turns,
                max_tokens,
            } => {
                run(
                    &cfg, &env, lang, provider, text, frame, live, platform, language, max_turns, max_tokens,
                )
                .await
            }
            Cmd::Models {
                provider,
                vision,
                tools,
                json,
                refresh,
            } => {
                models(
                    &cfg,
                    &env,
                    lang,
                    provider,
                    CatalogFlags {
                        vision,
                        tools,
                        json,
                        refresh,
                    },
                )
                .await
            }
            Cmd::Providers => providers(&cfg, &env),
            Cmd::Doctor { provider, offline } => doctor(&cfg, &env, lang, &loaded, provider, offline).await,
            Cmd::Serve {
                host,
                port,
                provider,
                decider,
                stt,
                stt_language,
                pointer,
                exit_with_stdin,
                runs_dir,
            } => {
                let mut cfg = cfg.clone();
                if let Some(dir) = runs_dir {
                    if dir.trim().is_empty() {
                        return Err(
                            "runs_dir cannot be blank (check --runs-dir, FREEFALL_RUNS_DIR or the config file)".into(),
                        );
                    }
                    cfg.runs_dir = dir;
                    cfg.log_sessions = true;
                }
                cfg.pointer = pointer.unwrap_or(cfg.pointer);
                cfg.provider = provider.unwrap_or(cfg.provider);
                cfg.decider = decider.unwrap_or(cfg.decider);
                cfg.stt = stt.unwrap_or(cfg.stt);
                cfg.stt_language = normalize_language(&stt_language.unwrap_or(cfg.stt_language))?;
                let with_app = env.get("FREEFALL_EXIT_WITH_APP").as_deref() == Some("1");
                serve(cfg, &host, port, exit_with_stdin || with_app).await
            }
            Cmd::Notes { json, cmd } => Ok(notes::run(&cfg, &env, lang, cmd, json)),
            Cmd::Bench {
                target,
                n,
                frame,
                provider,
                provider_n,
            } => {
                let o = bench::Options {
                    target: &target,
                    n,
                    frame: frame.as_deref(),
                    provider: provider.as_deref(),
                    provider_n,
                };
                bench::run(o, &cfg, &env, lang).await.map(ExitCode::from)
            }
            Cmd::Mcp { http } => mcp::run(http).await,
            Cmd::Update { .. } | Cmd::SpeechModel { .. } | Cmd::Replay { .. } => {
                unreachable!("handled before the config is read")
            }
        }
    });
    match result {
        Ok(code) => code,
        Err(e) => {
            print_error(lang, &e);
            ExitCode::FAILURE
        }
    }
}

type Res = Result<ExitCode, String>;

/// One startup line naming the brain binary, so a log shows whether the app
/// ran the brain bundled in Freefall.app (`brain/` with its manifest) or
/// another one. Like Python's `brain python: ...` line.
fn brain_line() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent();
    let bundled = dir.is_some_and(|d| d.file_name().is_some_and(|n| n == "brain") && d.join("manifest.json").is_file());
    let origin = if bundled {
        "bundled in Freefall.app"
    } else {
        "not bundled"
    };
    format!(
        "brain: {} (rustfall {}, {origin})",
        exe.display(),
        env!("CARGO_PKG_VERSION")
    )
}

async fn serve(cfg: Config, host: &str, port: u16, exit_with_stdin: bool) -> Res {
    let pointer = if rustfall_point::is_off(&cfg.pointer) {
        None
    } else {
        match rustfall_point::pointer_url(&cfg.pointer, &cfg) {
            Ok(url) => Some(url),
            Err(e) => {
                eprintln!("error: {e}");
                return Ok(ExitCode::from(2));
            }
        }
    };
    let listener = match tokio::net::TcpListener::bind((host, port)).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            let check = if cfg!(windows) {
                format!("netstat -ano | findstr :{port}")
            } else {
                format!("lsof -i :{port}")
            };
            return Err(format!(
                "port {port} is already in use. Another brain may be running (check with: {check}), or pass --port."
            ));
        }
        Err(e) => return Err(format!("cannot listen on {host}:{port}: {e}")),
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    // Tests and apps that start the brain on port 0 read this line first.
    // They may close the pipe after it: later lines must not end the brain.
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "PORT {port}");
    let _ = writeln!(out, "{}", brain_line());
    if split_spec(&cfg.stt).0 == rustfall_voice::stt::LOCAL_VENDOR {
        let _ = match rustfall_voice::stt::loopback_url(
            &cfg.base_url_unchecked(rustfall_voice::stt::LOCAL_VENDOR, &ProcessEnv),
        ) {
            Ok(url) => writeln!(out, "speech-to-text {} at {url}: audio stays on this Mac", cfg.stt),
            Err(e) => writeln!(out, "speech-to-text {} is refused: {e}", cfg.stt),
        };
    }
    if rustfall_voice::stt::is_local_model(&cfg.stt) {
        // As `freefall serve`: say why push to talk cannot work yet, else
        // load the model now so the first utterance does not wait.
        match rustfall_voice::local::problem(&cfg.stt, &ProcessEnv) {
            Some(why) => {
                let _ = writeln!(out, "note: push to talk will not work yet. {why}");
            }
            None => rustfall_voice::stt::LocalModel::new(&cfg.stt, &cfg.stt_language, &ProcessEnv).preload(),
        }
    }
    if let Some(url) = pointer {
        let _ = writeln!(
            out,
            "pointer lane: {} at {url} (used only by clients with a target app)",
            cfg.pointer
        );
    }
    let _ = writeln!(
        out,
        "brain listening on ws://{host}:{port}/v1/session (provider={} decider={})",
        cfg.provider,
        rustfall_brain::decide::decider_spec(&cfg, &ProcessEnv)
    );
    let _ = out.flush();
    let hub = rustfall_server::Hub::new(std::sync::Arc::new(rustfall_server::ServerConfig::new(
        cfg,
        Box::new(ProcessEnv),
    )));
    // `rustfall mcp` (or `freefall mcp`) reaches the app's session through this channel. The
    // brain still serves the app without it.
    let _control = match rustfall_server::control::start(hub.clone(), port).await {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("warning: MCP control channel unavailable: {e}");
            None
        }
    };
    let server = hub.serve(listener);
    if !exit_with_stdin {
        return server.await.map(|_| ExitCode::SUCCESS).map_err(|e| e.to_string());
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = tx.send(());
    });
    tokio::select! {
        r = server => r.map(|_| ExitCode::SUCCESS).map_err(|e| e.to_string()),
        _ = rx => Ok(ExitCode::SUCCESS),
    }
}

fn ms(d: Duration) -> String {
    format!("{} ms", d.as_millis())
}

#[allow(clippy::too_many_arguments)]
async fn run(
    cfg: &Config,
    env: &dyn Env,
    lang: Lang,
    provider: Option<String>,
    text: String,
    frame: Option<PathBuf>,
    live: bool,
    platform: Option<String>,
    language: Option<String>,
    max_turns: Option<u32>,
    max_tokens: Option<u32>,
) -> Res {
    if live {
        return Err("--live is not in Rustfall yet (milestone M5); use `freefall run --live` for now".into());
    }
    let spec = provider.unwrap_or_else(|| cfg.provider.clone());
    let p = get_provider(&spec, cfg, env).map_err(|e| e.to_string())?;
    let platform = match platform.as_deref() {
        None => Platform::local(),
        Some(s) => Platform::parse(s).ok_or(format!("unknown platform {s:?}: use macos, windows or linux"))?,
    };
    let language = normalize_language(&language.unwrap_or_else(|| cfg.stt_language.clone()))?;
    let frame = match frame {
        Some(path) => {
            let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            Frame::from_image_bytes(&bytes, cfg.max_edge, cfg.jpeg_quality)?
        }
        None if spec.starts_with("fake") => Frame::solid(1280, 800, [236, 236, 236]),
        None => return Err("--frame PATH is required: Rustfall cannot capture the screen yet (milestone M5)".into()),
    };
    if !p.supports_images() {
        eprintln!(
            "note: {} is set to vision = false, so the model plans without the screenshot",
            p.name()
        );
    }
    let o = DryRunOptions {
        task: text,
        frame,
        platform,
        language,
        max_turns: max_turns.unwrap_or_else(|| cfg.turns_for("dry-run")),
        max_tokens: max_tokens.unwrap_or(cfg.max_tokens),
    };
    let (name, format, space) = (
        p.name(),
        rustfall_llm::format_label(p.as_ref()),
        p.coordinate_space().as_str(),
    );
    let (w, h) = (o.frame.width, o.frame.height);
    println!(
        "{}",
        lang.pick(
            format!("dry run: {name} ({format}), screenshot {w}x{h}, coordinates in {space}; nothing is executed"),
            format!("演练：{name}（{format}），截图 {w}x{h}，坐标系 {space}；不会执行任何操作"),
        )
    );
    let outcome = dryrun::run(p.as_ref(), &o, |ev| match ev {
        Event::Turn { turn, max_turns } => println!(
            "{}",
            lang.pick(
                format!("turn {turn} of {max_turns}"),
                format!("第 {turn} 轮，共 {max_turns} 轮")
            )
        ),
        Event::Command(c, v) => {
            let tag = match v.action {
                Action::Deny => "refused",
                Action::Confirm => "would ask",
                Action::Allow if MUTATING.contains(&c.verb.as_str()) => "would run",
                Action::Allow => "plan",
            };
            let mut line = format!("  {tag:>9}: {}", describe_command(&c));
            if let Some(src) = c.source.as_ref().filter(|s| *s != &c.raw) {
                line += &format!("  (model wrote: {src})");
            }
            if v.action != Action::Allow {
                line += &format!("  ({})", v.reason);
            }
            println!("{line}");
        }
        Event::Rejected(r) => println!("  {:>9}: {}  ({})", "rejected", r.raw, r.reason),
        Event::Prose(text) => println!("  {:>9}: {text}", "(prose)"),
        Event::TurnDone {
            first_token,
            total,
            tokens_in,
            tokens_out,
            ..
        } => {
            let first = first_token.map_or("-".into(), ms);
            let toks = match (tokens_in, tokens_out) {
                (Some(i), Some(o)) => format!(", {i} in / {o} out tokens"),
                _ => String::new(),
            };
            let total = ms(total);
            println!(
                "{}",
                lang.pick(
                    format!("  first token {first}, turn {total}{toks}"),
                    format!("  首个词元 {first}，本轮 {total}{toks}"),
                )
            );
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    match outcome.status {
        Status::Done(summary) => {
            let (t, n) = (outcome.turns, outcome.commands.len());
            println!(
                "{}",
                lang.pick(
                    format!("result: done after {t} turn(s), {n} command(s): {summary}"),
                    format!("结果：{t} 轮后完成，共 {n} 条命令：{summary}"),
                )
            );
            Ok(ExitCode::SUCCESS)
        }
        Status::NoCommands => {
            let t = outcome.turns;
            println!(
                "{}",
                lang.pick(
                    format!("result: the model wrote no command lines in turn {t}"),
                    format!("结果：模型在第 {t} 轮没有写出命令行"),
                )
            );
            Ok(ExitCode::FAILURE)
        }
        Status::OutOfTurns => {
            let (t, n) = (outcome.turns, outcome.commands.len());
            println!(
                "{}",
                lang.pick(
                    format!("result: unfinished after {t} turn(s), {n} command(s)"),
                    format!("结果：{t} 轮后仍未完成，共 {n} 条命令"),
                )
            );
            Ok(ExitCode::FAILURE)
        }
    }
}

struct CatalogFlags {
    vision: bool,
    tools: bool,
    json: bool,
    refresh: bool,
}

async fn models(cfg: &Config, env: &dyn Env, lang: Lang, provider: Option<String>, flags: CatalogFlags) -> Res {
    let spec = provider.unwrap_or_else(|| cfg.provider.clone());
    let (vendor, _) = split_spec(&spec);
    if catalog::VENDORS.contains(&vendor.as_str()) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let cat = catalog::load(&vendor, cfg, env, flags.refresh, now, catalog::builtin_tested())
            .await
            .map_err(|e| e.to_string())?;
        print!("{}", catalog::render(&cat, flags.vision, flags.tools, flags.json, lang));
        return Ok(ExitCode::SUCCESS);
    }
    if flags.vision || flags.tools || flags.json || flags.refresh {
        return Err(format!(
            "--vision, --tools, --json and --refresh work with --provider {} only",
            catalog::VENDORS.join(" or ")
        ));
    }
    let list = rustfall_llm::models::list_models(&vendor, cfg, env)
        .await
        .map_err(|e| e.to_string())?;
    if list.is_empty() {
        println!("{vendor}: {}", lang.pick("no models", "没有模型"));
        return Ok(ExitCode::SUCCESS);
    }
    for m in &list {
        let tag = match m.vision {
            Some(true) => lang.pick("  (reads images)", "  （能看图）"),
            Some(false) => lang.pick("  (text only)", "  （只能读文字）"),
            None => String::new(),
        };
        println!("{vendor}:{}{tag}", m.id);
    }
    Ok(ExitCode::SUCCESS)
}

fn providers(cfg: &Config, env: &dyn Env) -> Res {
    let mut names: Vec<String> = VENDORS
        .iter()
        .filter(|v| **v != "fake")
        .map(|v| v.to_string())
        .collect();
    names.extend(cfg.providers.keys().cloned());
    for name in names {
        let Some((format, base_vendor)) = resolve_vendor(&name, cfg) else {
            continue;
        };
        let url = cfg.base_url_unchecked(&base_vendor, env);
        let origin = if cfg.providers.contains_key(&name) {
            "config"
        } else {
            "built in"
        };
        println!("{name:<18} {:<17} {url:<52} {origin}", format.as_str());
    }
    println!("fake               scripted          (offline demo: fake:demo)");
    Ok(ExitCode::SUCCESS)
}

async fn doctor(
    cfg: &Config,
    env: &dyn Env,
    lang: Lang,
    loaded: &rustfall_config::Loaded,
    provider: Option<String>,
    offline: bool,
) -> Res {
    let t = |en: &str, zh: &str| lang.pick(en, zh);
    if loaded.files.is_empty() {
        println!(
            "{}",
            t("config: defaults (no config file)", "配置：默认值（没有配置文件）")
        );
    }
    for f in &loaded.files {
        println!("{}{}", t("config: ", "配置："), f.display());
    }
    let spec = provider.unwrap_or_else(|| cfg.provider.clone());
    let p: Box<dyn Provider> = match get_provider(&spec, cfg, env) {
        Ok(p) => p,
        Err(e) => {
            println!(
                "{}",
                lang.pick(format!("provider {spec}: FAIL {e}"), format!("模型 {spec}：失败 {e}"))
            );
            return Ok(ExitCode::FAILURE);
        }
    };
    let (vendor, _) = split_spec(&spec);
    println!(
        "{}{} ({})",
        t("provider: ", "模型："),
        p.name(),
        rustfall_llm::format_label(p.as_ref())
    );
    if !p.base_url().is_empty() {
        println!("{}{}", t("base URL: ", "接口地址："), p.base_url());
    }
    // Realtime planners use their vendor's key.
    let base = match vendor.as_str() {
        "openai-realtime" | "realtime" => Some("openai".to_string()),
        "gemini-live" => Some("gemini".to_string()),
        _ => resolve_vendor(&vendor, cfg).map(|(_, v)| v),
    };
    if let Some(base_vendor) = base {
        let key_vendor = if cfg.key_envs.contains_key(&base_vendor) {
            base_vendor.clone()
        } else {
            "openai-compatible".into()
        };
        match cfg.api_key_source(&key_vendor, env) {
            Some(name) => println!(
                "{}",
                lang.pick(format!("key: from {name}"), format!("密钥：来自 {name}"))
            ),
            None if rustfall_llm::http::is_loopback_url(p.base_url()) => {
                println!("{}", t("key: none (local server)", "密钥：无（本地服务器）"))
            }
            None => {
                let envs = cfg.key_envs.get(&key_vendor).map_or(String::new(), |e| e.join(" or "));
                println!(
                    "{}",
                    lang.pick(format!("key: none set ({envs})"), format!("密钥：未设置（{envs}）"))
                )
            }
        }
    }
    println!("{}{}", t("coordinates: ", "坐标系："), p.coordinate_space().as_str());
    // Local status commands only: nothing is sent anywhere.
    let selected = Config {
        provider: spec.clone(),
        ..cfg.clone()
    };
    let (line, fix) = rustfall_llm::chatgpt::plan_check(&selected, env).await;
    println!("{}{line}", t("ChatGPT plan: ", "ChatGPT 订阅："));
    if let Some(fix) = fix {
        println!("{}{}", t("  fix: ", "  修复："), lang.tr(&fix));
    }
    println!(
        "{}",
        t(
            "Agent CLIs signed in on this computer (their own status command only):",
            "这台电脑上已登录的代理 CLI（只运行它们自己的状态命令）："
        )
    );
    let home = rustfall_llm::chatgpt::trust::home(env);
    let found = rustfall_llm::accounts::detect(&cfg.codex_bin, env, &home, rustfall_llm::accounts::TIMEOUT).await;
    for line in rustfall_llm::accounts::summary(&found) {
        println!("  {line}");
    }
    if offline {
        return Ok(ExitCode::SUCCESS);
    }
    let r = rustfall_llm::probe::probe(p.as_ref()).await;
    if let Some(err) = r.error {
        println!("{}{}", t("model: FAIL ", "模型：失败 "), lang.tr(&err));
        return Ok(ExitCode::FAILURE);
    }
    let first = r.first_token.map_or("-".into(), ms);
    let (reply, total) = (r.reply.trim(), ms(r.total));
    println!(
        "{}",
        lang.pick(
            format!("model: answers ({reply:?}), first token {first}, total {total}"),
            format!("模型：有回答（{reply:?}），首个词元 {first}，总计 {total}"),
        )
    );
    if !p.supports_images() {
        println!(
            "{}",
            t(
                "images: not sent (vision = false in config)",
                "图片：不发送（配置里 vision = false）"
            )
        );
    } else if r.sees_images {
        println!(
            "{}",
            t(
                "images: OK, the model named the colour of a test image",
                "图片：正常，模型说出了测试图片的颜色"
            )
        );
    } else {
        println!(
            "{}",
            t(
                "images: WARN, the model did not name the colour of a test image; it may not read screenshots",
                "图片：警告，模型没说出测试图片的颜色；它可能看不懂截图"
            )
        );
    }
    let (line, fix) = rustfall_point::check(cfg, env).await;
    println!("{}{line}", t("pointer lane: ", "指点通道："));
    if let Some(fix) = fix {
        println!("{}{fix}", t("  fix: ", "  修复："));
    }
    let (line, fix) = rustfall_voice::check(cfg, env).await;
    println!("{}{line}", t("voice (speech-to-text): ", "语音（语音转文字）："));
    if let Some(fix) = fix {
        println!("{}{fix}", t("  fix: ", "  修复："));
    }
    Ok(ExitCode::SUCCESS)
}
