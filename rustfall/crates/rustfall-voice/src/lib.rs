//! Push to talk (`src/freefall/audio/`): speech to text and what an
//! utterance asks for. The app sends 24 kHz PCM16 while the talk keys are
//! held; `serve` transcribes it when they are let go and starts the task,
//! or stops the running one on a stop word.

use std::time::Duration;

use rustfall_config::{Config, Env, split_spec};

pub mod local;
pub mod speech_models;
pub mod stt;
pub mod utterance;

/// The on-device speech models (`local_speech.MODELS`, [`speech_models`]).
pub const LOCAL_MODELS: &[&str] = &["parakeet:v3", "canary:180m-flash", "whisper:small", "whisper:turbo"];

/// The command that starts a local Whisper server the way Freefall expects.
pub const LOCAL_STT_START: &str =
    "whisper-server --host 127.0.0.1 --port 8178 --inference-path /v1/audio/transcriptions -l auto -m <model.bin>";

/// The doctor's line for speech to text: (status, fix). Sends no audio.
pub async fn check(cfg: &Config, env: &dyn Env) -> (String, Option<String>) {
    let (vendor, _) = split_spec(&cfg.stt);
    let lang = if cfg.stt_language.is_empty() {
        ", language auto".to_string()
    } else {
        format!(
            ", language {}",
            rustfall_brain::prompt::language_name(&cfg.stt_language).unwrap_or_else(|e| e)
        )
    };
    if vendor == "fake" {
        return (format!("{} (scripted, no audio is sent anywhere){lang}", cfg.stt), None);
    }
    if stt::is_local_model(&cfg.stt) {
        // Python's doctor has no line of its own for these; this one says
        // whether the model can run (files and ONNX Runtime), without loading it.
        return match local::problem(&cfg.stt, env) {
            None => (
                format!(
                    "{}, on-device (ONNX Runtime), audio stays on this computer{lang}",
                    cfg.stt
                ),
                None,
            ),
            Some(why) => (
                format!("{}, on-device, audio stays on this computer: NOT READY{lang}", cfg.stt),
                Some(why),
            ),
        };
    }
    if vendor != stt::LOCAL_VENDOR {
        let where_ = match cfg.base_url(&vendor, env) {
            Ok(u) if !u.is_empty() => u,
            _ => vendor.clone(),
        };
        let needs_key = !stt::KEYLESS_VENDORS.contains(&vendor.as_str()) && cfg.key_envs.contains_key(&vendor);
        let missing = needs_key && cfg.api_key(&vendor, env).is_none();
        let line = format!(
            "{}, audio is sent to {where_}{lang}{}",
            cfg.stt,
            if missing { " (key missing)" } else { "" }
        );
        let fix = missing.then(|| {
            let envs = cfg.key_envs.get(&vendor).map(|e| e.join(" or ")).unwrap_or_default();
            format!(
                "Voice uses {}, which needs {envs}. Set it, or keep the voice on this computer with a local \
                 Whisper server: --stt whisper-local.",
                cfg.stt
            )
        });
        return (line, fix);
    }
    let base = cfg.base_url_unchecked(stt::LOCAL_VENDOR, env);
    let status = stt::probe_local(&base, Duration::from_secs(1)).await;
    let line = format!("{}, audio stays on this computer: {status}{lang}", cfg.stt);
    if status.starts_with("answers") {
        return (line, None);
    }
    if status.starts_with("REFUSED") {
        return (
            line,
            Some(format!(
                "The local speech-to-text URL is not on this computer ({base}). Set \
                 FREEFALL_WHISPER_LOCAL_BASE_URL=http://127.0.0.1:8178/v1."
            )),
        );
    }
    (
        line,
        Some(format!(
            "Voice is set to stay on this computer, but no local Whisper server answers at {base}. Start one: \
             {LOCAL_STT_START}"
        )),
    )
}
