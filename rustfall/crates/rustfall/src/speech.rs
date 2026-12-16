//! `rustfall speech-model install|status|remove [MODEL]`: the short lines
//! the app's Settings > Voice reads (`cmd_speech_model` in cli.py).
//!
//! - status: "needs-runtime" when ONNX Runtime is not found, then
//!   "<spec> ready|missing" for each model ("ready" only if it can run).
//! - install: "progress 0.42" lines, then "ready" or "error <why>"; refused
//!   without ONNX Runtime, as Python refuses without its local-stt extra.
//!   SIGTERM (Cancel in the app) or Ctrl-C deletes the partial file.
//! - remove: "missing" or "error <why>".

use std::process::ExitCode;

use rustfall_config::Env;
use rustfall_config::i18n::Lang;
use rustfall_voice::local::{NO_RUNTIME, runtime_path};
use rustfall_voice::speech_models::{self as sm, Fetch};

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Action {
    Install,
    Status,
    Remove,
}

pub fn specs() -> Vec<&'static str> {
    sm::catalog().models.iter().map(|m| m.spec.as_str()).collect()
}

fn say(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

pub fn run(action: Action, spec: Option<String>, env: &dyn Env, lang: Lang) -> ExitCode {
    let spec = spec.unwrap_or_else(|| sm::catalog().default.clone());
    let model = sm::model(&spec).expect("clap checked the model");
    let folder = sm::model_dir(env, model);
    match action {
        Action::Remove => match sm::remove(&folder) {
            Ok(()) => {
                say("missing");
                ExitCode::SUCCESS
            }
            Err(e) => {
                say(&format!("error {}", lang.tr(&e.0)));
                ExitCode::FAILURE
            }
        },
        Action::Status => {
            let runtime = runtime_path(env).is_some();
            if !runtime {
                say("needs-runtime");
                eprintln!("{}", lang.tr(NO_RUNTIME));
            }
            for m in &sm::catalog().models {
                // A model that cannot run is offered for download again.
                let state = if runtime && sm::installed(&sm::model_dir(env, m), m) {
                    "ready"
                } else {
                    "missing"
                };
                say(&format!("{} {state}", m.spec));
            }
            ExitCode::SUCCESS
        }
        Action::Install => {
            if runtime_path(env).is_none() {
                say(&format!("error {}", lang.tr(NO_RUNTIME)));
                return ExitCode::FAILURE;
            }
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            let fetch = Fetch::new(sm::other_copies(env));
            let mut shown = -1i64;
            let mut progress = |p: f64| {
                let pct = (p * 100.0) as i64;
                if pct > shown {
                    shown = pct;
                    say(&format!("progress {p:.2}"));
                }
            };
            let result = rt.block_on(async {
                tokio::select! {
                    r = sm::install(model, &folder, &fetch, &mut progress) => Some(r),
                    () = stopped() => None,
                }
            });
            match result {
                // Dropping the install deleted its partial file.
                None => ExitCode::from(143),
                Some(Ok(_)) => {
                    say("ready");
                    ExitCode::SUCCESS
                }
                Some(Err(e)) => {
                    say(&format!("error {}", lang.tr(&e.0)));
                    ExitCode::FAILURE
                }
            }
        }
    }
}

/// SIGTERM or Ctrl-C. Never, if neither can be watched.
async fn stopped() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let term = async {
            match signal(SignalKind::terminate()) {
                Ok(mut term) => {
                    term.recv().await;
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = term => {}
            () = ctrl_c => {}
        }
    }
    #[cfg(not(unix))]
    ctrl_c.await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text this command shows the user has a Chinese version.
    #[test]
    fn texts_have_a_translation() {
        for t in [
            NO_RUNTIME,
            "The speech model whisper:small is not downloaded. Download it in Settings > Voice, or run: rustfall \
             speech-model install whisper:small",
            "Cannot load ONNX Runtime (/x/libonnxruntime.so): bad file",
            "Cannot create the speech model folder: Not a directory",
            "Download failed (ConnectError). Check your connection and try again.",
            "The downloaded file vocab.txt is not the expected one. Try again.",
            "Cannot save the speech model: Permission denied",
            "Cannot remove the speech model: Permission denied",
        ] {
            assert_ne!(Lang::Zh.tr(t), t, "no Chinese for {t:?}");
        }
    }
}
