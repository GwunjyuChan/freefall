//! On-device speech models (`src/freefall/audio/local_speech.py`): the
//! catalog of open models, and fetching, checking and removing their files.
//!
//! The catalog (`speech_models.json`) is generated from the Python brain's
//! `MODELS` by `scripts/gen_speech_models.py`, so both download the same
//! files from one pinned revision and check each against its SHA-256. A file
//! appears under its name only after its hash matched, so a stopped download
//! never looks installed. Running a model comes next (M3e-2).

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use rustfall_config::Env;
use serde_json::Value;

/// Where the files come from; tests point it at a fake.
pub const HUB: &str = "https://huggingface.co";
const CHUNK: usize = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFile {
    /// The name it is saved under.
    pub name: String,
    /// Its path in the repository.
    pub remote: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechModel {
    pub spec: String,
    pub folder: String,
    pub repo: String,
    pub revision: String,
    pub files: Vec<ModelFile>,
    /// onnx-asr's model type: nemo-conformer-tdt, nemo-conformer-aed, whisper.
    pub kind: String,
    /// The file name suffix the runtime looks for (int8, mix, quantized).
    pub variant: String,
    /// The model must be told the language, one of these; empty detects it.
    pub languages: Vec<String>,
}

impl SpeechModel {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn url(&self, hub: &str, file: &ModelFile) -> String {
        format!(
            "{}/{}/resolve/{}/{}",
            hub.trim_end_matches('/'),
            self.repo,
            self.revision,
            file.remote
        )
    }
}

pub struct Catalog {
    pub default: String,
    /// The sample rate the models take.
    pub rate: u32,
    /// Runtime threads: more is slower for Parakeet on the machines measured.
    pub threads: usize,
    pub models: Vec<SpeechModel>,
}

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_string()
}

/// The generated catalog, in the Python brain's order.
pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("speech_models.json")).expect("speech_models.json");
        let models = v["models"]
            .as_array()
            .expect("models")
            .iter()
            .map(|m| SpeechModel {
                spec: text(m, "spec"),
                folder: text(m, "folder"),
                repo: text(m, "repo"),
                revision: text(m, "revision"),
                files: m["files"]
                    .as_array()
                    .expect("files")
                    .iter()
                    .map(|f| ModelFile {
                        name: text(f, "name"),
                        remote: text(f, "remote"),
                        size: f["size"].as_u64().expect("size"),
                        sha256: text(f, "sha256"),
                    })
                    .collect(),
                kind: text(m, "kind"),
                variant: text(m, "variant"),
                languages: m["languages"]
                    .as_array()
                    .expect("languages")
                    .iter()
                    .map(|l| l.as_str().unwrap_or_default().to_string())
                    .collect(),
            })
            .collect();
        Catalog {
            default: text(&v, "default"),
            rate: v["rate"].as_u64().expect("rate") as u32,
            threads: v["threads"].as_u64().expect("threads") as usize,
            models,
        }
    })
}

pub fn model(spec: &str) -> Option<&'static SpeechModel> {
    catalog().models.iter().find(|m| m.spec == spec)
}

fn home(env: &dyn Env) -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    PathBuf::from(env.get(var).unwrap_or_default())
}

fn expand_user(p: &str, env: &dyn Env) -> PathBuf {
    match p.strip_prefix('~') {
        Some("") => home(env),
        Some(rest) if rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => home(env).join(&rest[1..]),
        _ => PathBuf::from(p),
    }
}

/// `FREEFALL_MODELS_DIR`, else the app's folder on macOS, else `~/.freefall/models`.
pub fn models_root(env: &dyn Env) -> PathBuf {
    match env.get("FREEFALL_MODELS_DIR").filter(|r| !r.is_empty()) {
        Some(root) => expand_user(&root, env),
        None if cfg!(target_os = "macos") => home(env).join("Library/Application Support/Freefall/models"),
        None => home(env).join(".freefall").join("models"),
    }
}

pub fn model_dir(env: &dyn Env, m: &SpeechModel) -> PathBuf {
    models_root(env).join(&m.folder)
}

/// Model folders of another app that may hold the same files (Handy).
pub fn other_copies(env: &dyn Env) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![home(env).join("Library/Application Support/com.pais.handy/models")]
    } else {
        Vec::new()
    }
}

fn size_of(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// Sizes only: the hashes were checked when the files were written.
pub fn installed(folder: &Path, m: &SpeechModel) -> bool {
    m.files.iter().all(|f| size_of(&folder.join(&f.name)) == Some(f.size))
}

/// Why a model cannot be fetched or removed. The text is for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechModelError(pub String);

impl std::fmt::Display for SpeechModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SpeechModelError {}

/// Python's `exc.strerror`: the OS text without " (os error N)".
pub fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) if s.ends_with(')') => s[..i].to_string(),
        _ => s,
    }
}

/// httpx's exception class name for a failed request, as Python shows it.
fn http_error_name(e: &reqwest::Error) -> &'static str {
    if e.is_status() {
        "HTTPStatusError"
    } else if e.is_timeout() && e.is_connect() {
        "ConnectTimeout"
    } else if e.is_timeout() {
        "ReadTimeout"
    } else if e.is_connect() {
        "ConnectError"
    } else if e.is_redirect() {
        "TooManyRedirects"
    } else if e.is_body() || e.is_decode() {
        "ReadError"
    } else {
        "TransportError"
    }
}

enum Fail {
    Io(std::io::Error),
    Http(&'static str),
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Io(e)
    }
}

/// One file being written: a temporary `.part` next to the target, renamed
/// over it when the bytes and the hash match, deleted otherwise (also when
/// the install is dropped mid-way).
struct Saver<'a> {
    target: &'a Path,
    file: &'a ModelFile,
    part: tempfile::NamedTempFile,
    digest: ring::digest::Context,
    got: u64,
}

impl<'a> Saver<'a> {
    fn new(folder: &Path, target: &'a Path, file: &'a ModelFile) -> std::io::Result<Self> {
        let part = tempfile::Builder::new()
            .prefix(&format!("{}.", file.name))
            .suffix(".part")
            .tempfile_in(folder)?;
        Ok(Saver {
            target,
            file,
            part,
            digest: ring::digest::Context::new(&ring::digest::SHA256),
            got: 0,
        })
    }

    /// False when the source has more bytes than the file should.
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<bool> {
        self.got += chunk.len() as u64;
        if self.got > self.file.size {
            return Ok(false);
        }
        self.part.write_all(chunk)?;
        self.digest.update(chunk);
        Ok(true)
    }

    fn finish(self) -> std::io::Result<bool> {
        let hex: String = self
            .digest
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if hex != self.file.sha256 {
            return Ok(false);
        }
        self.part.as_file().sync_all()?;
        self.part.persist(self.target).map_err(|e| e.error)?;
        Ok(true)
    }
}

/// How one install runs: where from, which copies to reuse.
pub struct Fetch {
    pub hub: String,
    pub copies: Vec<PathBuf>,
    pub client: reqwest::Client,
}

impl Fetch {
    /// Hugging Face through the system proxy, 30 s to connect and per read.
    pub fn new(copies: Vec<PathBuf>) -> Fetch {
        Fetch::with_hub(HUB, copies)
    }

    pub fn with_hub(hub: &str, copies: Vec<PathBuf>) -> Fetch {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(30))
            .build()
            .expect("http client");
        Fetch {
            hub: hub.to_string(),
            copies,
            client,
        }
    }
}

/// Copy or download the model into `folder`; `progress` gets the fraction
/// done (0..=1), never going down.
pub async fn install(
    m: &SpeechModel,
    folder: &Path,
    fetch: &Fetch,
    progress: &mut dyn FnMut(f64),
) -> Result<PathBuf, SpeechModelError> {
    if let Err(e) = std::fs::create_dir_all(folder) {
        return Err(SpeechModelError(format!(
            "Cannot create the speech model folder: {}",
            strerror(&e)
        )));
    }
    let total = m.total_size().max(1) as f64;
    let mut done = 0u64;
    for file in &m.files {
        let ok = match install_file(m, folder, file, fetch, done, total, progress).await {
            Ok(ok) => ok,
            Err(Fail::Http(name)) => {
                return Err(SpeechModelError(format!(
                    "Download failed ({name}). Check your connection and try again."
                )));
            }
            Err(Fail::Io(e)) => {
                return Err(SpeechModelError(format!(
                    "Cannot save the speech model: {}",
                    strerror(&e)
                )));
            }
        };
        if !ok {
            return Err(SpeechModelError(format!(
                "The downloaded file {} is not the expected one. Try again.",
                file.name
            )));
        }
        done += file.size;
    }
    Ok(folder.to_path_buf())
}

async fn install_file(
    m: &SpeechModel,
    folder: &Path,
    file: &ModelFile,
    fetch: &Fetch,
    done: u64,
    total: f64,
    progress: &mut dyn FnMut(f64),
) -> Result<bool, Fail> {
    let target = folder.join(&file.name);
    let mut report = |got: u64| progress(((done + got) as f64 / total).min(1.0));
    let sources =
        std::iter::once(target.clone()).chain(fetch.copies.iter().map(|d| d.join(&m.folder).join(&file.remote)));
    for src in sources {
        if size_of(&src) != Some(file.size) {
            continue;
        }
        let mut saver = Saver::new(folder, &target, file)?;
        let mut reader = File::open(&src)?;
        let mut buf = vec![0u8; CHUNK];
        let mut fits = true;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if !saver.write(&buf[..n])? {
                fits = false;
                break;
            }
            report(saver.got);
        }
        drop(reader);
        if fits && saver.finish()? {
            return Ok(true);
        }
    }
    let http = |e: reqwest::Error| Fail::Http(http_error_name(&e));
    let mut resp = fetch
        .client
        .get(m.url(&fetch.hub, file))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(http)?;
    let mut saver = Saver::new(folder, &target, file)?;
    while let Some(chunk) = resp.chunk().await.map_err(http)? {
        if !saver.write(&chunk)? {
            return Ok(false);
        }
        report(saver.got);
    }
    Ok(saver.finish()?)
}

/// Delete the model's folder; a model that is not there is removed already.
pub fn remove(folder: &Path) -> Result<(), SpeechModelError> {
    match std::fs::remove_dir_all(folder) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !folder.exists() => Ok(()),
        Err(e) => Err(SpeechModelError(format!(
            "Cannot remove the speech model: {}",
            strerror(&e)
        ))),
    }
}
