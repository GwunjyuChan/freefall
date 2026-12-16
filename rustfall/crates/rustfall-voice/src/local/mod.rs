//! On-device speech to text (`local_speech.Model`): the catalog's models
//! run by ONNX Runtime on the CPU, the way onnx-asr runs them for the Python
//! brain. ONNX Runtime is a shared library found at run time (see
//! [`runtime_path`]), so Rustfall builds and runs without it; only these
//! models need it.

pub mod decode;
pub mod features;
pub mod net;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rustfall_config::Env;

use crate::speech_models::{self as sm, SpeechModel};
use decode::{Aed, Tdt, Whisper};
use net::{Net, OrtNet};

/// Said when no ONNX Runtime library is found.
pub const NO_RUNTIME: &str = "On-device speech needs ONNX Runtime, which this brain cannot find. Freefall's \
                              installer includes it; or set FREEFALL_ONNXRUNTIME to the path of the ONNX Runtime \
                              library (1.17 or newer).";

/// The library's file name on this system.
pub fn library_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else if cfg!(windows) {
        "onnxruntime.dll"
    } else {
        "libonnxruntime.so"
    }
}

/// Where ONNX Runtime is: `FREEFALL_ONNXRUNTIME`, else `ORT_DYLIB_PATH`,
/// else next to this program (also `../Frameworks` and `../lib`, as an app
/// bundle or an install lays it out). None if no such file exists.
pub fn runtime_path(env: &dyn Env) -> Option<PathBuf> {
    for var in ["FREEFALL_ONNXRUNTIME", "ORT_DYLIB_PATH"] {
        if let Some(p) = env.get(var).filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(p)).filter(|p| p.is_file());
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.to_path_buf(), dir.join("../Frameworks"), dir.join("../lib")]
        .into_iter()
        .map(|d| d.join(library_name()))
        .find(|p| p.is_file())
}

/// Load ONNX Runtime once per process; later calls return the first result.
pub fn load_runtime(path: &Path) -> Result<(), String> {
    static LOADED: OnceLock<Result<(), String>> = OnceLock::new();
    LOADED
        .get_or_init(|| {
            let builder =
                ort::init_from(path).map_err(|e| format!("Cannot load ONNX Runtime ({}): {e}", path.display()))?;
            builder.with_name("rustfall").commit();
            Ok(())
        })
        .clone()
}

/// Why this model cannot run now and what to do about it, or None.
pub fn problem(spec: &str, env: &dyn Env) -> Option<String> {
    let Some(m) = sm::model(spec) else {
        return Some(format!("{spec} is not an on-device speech model"));
    };
    if runtime_path(env).is_none() {
        return Some(NO_RUNTIME.to_string());
    }
    if !sm::installed(&sm::model_dir(env, m), m) {
        return Some(format!(
            "The speech model {spec} is not downloaded. Download it in Settings > Voice, or run: rustfall \
             speech-model install {spec}"
        ));
    }
    None
}

/// The user's first preferred language the model knows, else its first:
/// `FREEFALL_SPEECH_LANGUAGE`, then `LANG`. (Python also asks macOS for the
/// preferred languages in between.)
pub fn language(supported: &[String], env: &dyn Env) -> String {
    for var in ["FREEFALL_SPEECH_LANGUAGE", "LANG"] {
        let tag = env.get(var).unwrap_or_default().replace('_', "-");
        let code = tag.split('-').next().unwrap_or("").to_lowercase();
        if supported.contains(&code) {
            return code;
        }
    }
    supported.first().cloned().unwrap_or_default()
}

enum Recognizer {
    Tdt(Tdt),
    Aed(Aed),
    Whisper(Whisper),
}

/// One loaded model. `transcribe` runs on the calling thread (seconds).
pub struct Model {
    pub spec: String,
    model: &'static SpeechModel,
    language: Option<String>,
    bank: &'static features::Fbank,
    recognizer: Recognizer,
}

fn read(dir: &Path, name: &str) -> Result<String, String> {
    std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{name}: {}", sm::strerror(&e)))
}

fn file<'a>(m: &'a SpeechModel, stem: &str) -> Result<&'a str, String> {
    m.files
        .iter()
        .map(|f| f.name.as_str())
        .find(|n| n.starts_with(stem) && n.ends_with(".onnx"))
        .ok_or_else(|| format!("{} has no {stem} file", m.spec))
}

impl Model {
    /// Load `spec` from `dir` with ONNX Runtime (already loaded).
    pub fn load(spec: &str, dir: &Path, env: &dyn Env) -> Result<Model, String> {
        let model = sm::model(spec).ok_or_else(|| format!("{spec} is not an on-device speech model"))?;
        let threads = sm::catalog()
            .threads
            .min(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
        let open = |stem: &str| -> Result<Box<dyn Net>, String> {
            Ok(Box::new(OrtNet::open(&dir.join(file(model, stem)?), threads)?))
        };
        let config: serde_json::Value =
            serde_json::from_str(&read(dir, "config.json")?).map_err(|e| format!("config.json: {e}"))?;
        // onnx-asr's preprocessor names: nemo{features_size}, whisper{num_mel_bins}.
        let bank = match model.kind.as_str() {
            "whisper" => format!("whisper{}", config["num_mel_bins"].as_u64().unwrap_or(80)),
            _ => format!("nemo{}", config["features_size"].as_u64().unwrap_or(80)),
        };
        let bank = features::fbank(&bank).ok_or_else(|| format!("no filter bank {bank}"))?;
        let recognizer = match model.kind.as_str() {
            "nemo-conformer-tdt" => Recognizer::Tdt(Tdt::new(
                open("encoder")?,
                open("decoder_joint")?,
                decode::nemo_vocab(&read(dir, "vocab.txt")?)?,
                &config,
            )?),
            "nemo-conformer-aed" => Recognizer::Aed(Aed::new(
                open("encoder")?,
                open("decoder")?,
                decode::nemo_vocab(&read(dir, "vocab.txt")?)?,
                &config,
            )?),
            "whisper" => Recognizer::Whisper(Whisper::new(
                open("encoder")?,
                open("decoder")?,
                &read(dir, "vocab.json")?,
                &read(dir, "added_tokens.json")?,
            )?),
            other => return Err(format!("unknown model kind {other}")),
        };
        Ok(Model {
            spec: spec.to_string(),
            model,
            language: (!model.languages.is_empty()).then(|| language(&model.languages, env)),
            bank,
            recognizer,
        })
    }

    /// PCM16 at `rate` to text; "" for less than 0.1 s. `language_hint`
    /// overrides the model's language for this utterance when it knows it.
    pub fn transcribe(&mut self, pcm: &[u8], rate: u32, language_hint: &str) -> Result<String, String> {
        let wave = features::to_wave(pcm, rate);
        if wave.len() < 16_000 / 10 {
            return Ok(String::new());
        }
        let language = if self.model.languages.iter().any(|l| l == language_hint) {
            Some(language_hint.to_string())
        } else {
            self.language.clone()
        };
        let bank = self.bank;
        let text = match &mut self.recognizer {
            Recognizer::Tdt(r) => {
                let f = features::nemo(&wave, bank);
                r.recognize(f.mels, f.frames, f.len, f.data)?
            }
            Recognizer::Aed(r) => {
                let f = features::nemo(&wave, bank);
                r.recognize(f.mels, f.frames, f.len, f.data, language.as_deref())?
            }
            Recognizer::Whisper(r) => {
                let f = features::whisper(&wave, bank);
                r.recognize(f.mels, f.frames, f.data, language.as_deref())?
            }
        };
        Ok(text.trim().to_string())
    }
}

/// Why the model cannot run, for the user; or a failure while running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalError {
    Problem(String),
    Failed(String),
}

/// The one loaded model, shared: one load and one utterance at a time.
static SHARED: Mutex<Option<Model>> = Mutex::new(None);

/// Load `spec` if it is not the loaded model, then transcribe `pcm` (None
/// only loads). Blocking: call it off the async runtime.
pub fn run(spec: &str, pcm: Option<(&[u8], u32)>, language_hint: &str, env: &dyn Env) -> Result<String, LocalError> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if shared.as_ref().is_none_or(|m| m.spec != spec) {
        if let Some(why) = problem(spec, env) {
            return Err(LocalError::Problem(why));
        }
        let path = runtime_path(env).expect("problem() checked it");
        load_runtime(&path).map_err(LocalError::Problem)?;
        *shared = None; // free the other one first
        let m = sm::model(spec).expect("problem() checked it");
        *shared = Some(Model::load(spec, &sm::model_dir(env, m), env).map_err(LocalError::Failed)?);
    }
    match pcm {
        Some((pcm, rate)) => shared
            .as_mut()
            .expect("loaded above")
            .transcribe(pcm, rate, language_hint)
            .map_err(LocalError::Failed),
        None => Ok(String::new()),
    }
}
