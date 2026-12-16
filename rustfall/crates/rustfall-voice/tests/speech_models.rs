//! Speech model storage against a fake Hugging Face on loopback, as
//! tests/test_local_speech.py and tests/test_speech_model_storage.py do.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustfall_voice::speech_models::{self as sm, Fetch, ModelFile, SpeechModel};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn sha(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The two files of a tiny model, by saved name.
fn files() -> BTreeMap<&'static str, Vec<u8>> {
    BTreeMap::from([("a.onnx", vec![b'a'; 5000]), ("vocab.txt", vec![b'b'; 10])])
}

fn tiny() -> SpeechModel {
    let data = files();
    let remote = |n: &str| if n == "a.onnx" { "onnx/a.onnx" } else { "vocab.txt" };
    SpeechModel {
        spec: "whisper:small".into(),
        folder: "tiny".into(),
        repo: "org/tiny".into(),
        revision: "abc123".into(),
        files: data
            .iter()
            .map(|(n, d)| ModelFile {
                name: n.to_string(),
                remote: remote(n).into(),
                size: d.len() as u64,
                sha256: sha(d),
            })
            .collect(),
        kind: "whisper".into(),
        variant: "int8".into(),
        languages: vec![],
    }
}

/// What the fake serves for a file name: its bytes, or None for a 404.
/// `stall` sends half of every body and then waits.
struct Web {
    hub: String,
    seen: Arc<Mutex<Vec<String>>>,
}

async fn web(data: BTreeMap<&'static str, Vec<u8>>, stall: bool) -> Web {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let data = Arc::new(data);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (data, log) = (data.clone(), log.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if sock.read(&mut b).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(b[0]);
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push(path.clone());
                let name = path.rsplit('/').next().unwrap_or("");
                match data.get(name) {
                    Some(body) => {
                        let h = format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(h.as_bytes()).await;
                        if stall {
                            let _ = sock.write_all(&body[..body.len() / 2]).await;
                            tokio::time::sleep(Duration::from_secs(60)).await;
                        } else {
                            let _ = sock.write_all(body).await;
                        }
                    }
                    None => {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                            .await;
                    }
                }
            });
        }
    });
    Web { hub, seen }
}

fn parts(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.ends_with(".part"))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn install_downloads_a_pinned_revision_and_reports_progress() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("models").join("tiny");
    let m = tiny();
    let w = web(files(), false).await;
    assert!(!sm::installed(&folder, &m));
    let mut steps = Vec::new();
    let got = sm::install(&m, &folder, &Fetch::with_hub(&w.hub, vec![]), &mut |p| steps.push(p))
        .await
        .unwrap();
    assert_eq!(got, folder);
    assert!(sm::installed(&folder, &m));
    assert_eq!(std::fs::read(folder.join("a.onnx")).unwrap(), files()["a.onnx"]);
    let seen = w.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        [
            "/org/tiny/resolve/abc123/onnx/a.onnx",
            "/org/tiny/resolve/abc123/vocab.txt"
        ]
    );
    assert!(
        steps.windows(2).all(|w| w[0] <= w[1]) && *steps.last().unwrap() == 1.0,
        "{steps:?}"
    );
    assert!(parts(&folder).is_empty());
    sm::remove(&folder).unwrap();
    assert!(!sm::installed(&folder, &m) && !folder.exists());
}

#[tokio::test]
async fn a_wrong_or_failed_download_never_looks_installed() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("tiny");
    let m = tiny();
    let mut wrong = files();
    wrong.insert("a.onnx", vec![b'x'; 5000]);
    let w = web(wrong, false).await;
    let e = sm::install(&m, &folder, &Fetch::with_hub(&w.hub, vec![]), &mut |_| {})
        .await
        .unwrap_err();
    assert_eq!(e.0, "The downloaded file a.onnx is not the expected one. Try again.");

    let mut too_long = files();
    too_long.insert("a.onnx", vec![b'a'; 5001]);
    let w = web(too_long, false).await;
    let e = sm::install(&m, &folder, &Fetch::with_hub(&w.hub, vec![]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(e.0.contains("not the expected"), "{e}");

    let only_a = BTreeMap::from([("a.onnx", files()["a.onnx"].clone())]);
    let w = web(only_a, false).await;
    let e = sm::install(&m, &folder, &Fetch::with_hub(&w.hub, vec![]), &mut |_| {})
        .await
        .unwrap_err();
    assert_eq!(
        e.0,
        "Download failed (HTTPStatusError). Check your connection and try again."
    );
    assert!(!sm::installed(&folder, &m) && parts(&folder).is_empty());

    // Nothing listens there any more.
    let gone = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let e = sm::install(&m, &folder, &Fetch::with_hub(&gone, vec![]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(e.0.starts_with("Download failed (Connect"), "{e}");
}

#[tokio::test]
async fn install_reuses_a_verified_copy() {
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("other");
    std::fs::create_dir_all(other.join("tiny/onnx")).unwrap();
    std::fs::write(other.join("tiny/onnx/a.onnx"), &files()["a.onnx"]).unwrap();
    std::fs::write(other.join("tiny/vocab.txt"), vec![b'z'; 10]).unwrap(); // right size, wrong content
    let folder = dir.path().join("models/tiny");
    let m = tiny();
    let w = web(files(), false).await;
    sm::install(&m, &folder, &Fetch::with_hub(&w.hub, vec![other]), &mut |_| {})
        .await
        .unwrap();
    assert!(sm::installed(&folder, &m));
    assert_eq!(*w.seen.lock().unwrap(), ["/org/tiny/resolve/abc123/vocab.txt"]);
    // Installed files are checked again, not fetched again.
    let w = web(BTreeMap::new(), false).await;
    sm::install(&m, &folder, &Fetch::with_hub(&w.hub, vec![]), &mut |_| {})
        .await
        .unwrap();
    assert!(w.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stopped_install_leaves_no_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("tiny");
    let m = tiny();
    let w = web(files(), true).await;
    let fetch = Fetch::with_hub(&w.hub, vec![]);
    let mut progress = |_| {};
    let run = sm::install(&m, &folder, &fetch, &mut progress);
    assert!(tokio::time::timeout(Duration::from_millis(500), run).await.is_err());
    assert!(folder.is_dir() && parts(&folder).is_empty() && !sm::installed(&folder, &m));
}

#[tokio::test]
async fn install_reports_an_unusable_model_folder() {
    let dir = tempfile::tempdir().unwrap();
    let occupied = dir.path().join("models");
    std::fs::write(&occupied, b"occupied").unwrap();
    let e = sm::install(
        &tiny(),
        &occupied.join("tiny"),
        &Fetch::with_hub("http://127.0.0.1:9", vec![]),
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(e.0.starts_with("Cannot create the speech model folder: "), "{e}");
    assert!(!e.0.contains("os error"), "{e}");
    assert_eq!(std::fs::read(&occupied).unwrap(), b"occupied");
}

#[test]
fn removing_an_absent_model_is_a_success() {
    let dir = tempfile::tempdir().unwrap();
    sm::remove(&dir.path().join("nothing")).unwrap();
}

#[test]
fn the_catalog_is_the_python_one_and_pinned() {
    let c = sm::catalog();
    let specs: Vec<&str> = c.models.iter().map(|m| m.spec.as_str()).collect();
    assert_eq!(specs, rustfall_voice::LOCAL_MODELS);
    assert_eq!(c.default, "parakeet:v3");
    assert_eq!((c.rate, c.threads), (16_000, 4));
    for m in &c.models {
        assert_eq!(m.revision.len(), 40, "{}", m.spec);
        assert!(m.files.iter().all(|f| f.sha256.len() == 64 && f.size > 0), "{}", m.spec);
    }
    let canary = sm::model("canary:180m-flash").unwrap();
    assert_eq!(canary.languages, ["en", "de", "es", "fr"]);
    let enc = canary
        .files
        .iter()
        .find(|f| f.name == "encoder-model.mix.onnx")
        .unwrap();
    assert_eq!(
        canary.url(sm::HUB, enc),
        "https://huggingface.co/istupakov/canary-180m-flash-onnx/resolve/a9b578f6113a23995e1e75224ead44db1582e74b/encoder-model.onnx"
    );
    assert!(sm::model("parakeet:v2").is_none());
}

#[test]
fn models_live_where_the_python_brain_keeps_them() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_str().unwrap().to_string();
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let env = BTreeMap::from([(var.to_string(), home.clone())]);
    let want = if cfg!(target_os = "macos") {
        dir.path().join("Library/Application Support/Freefall/models")
    } else {
        dir.path().join(".freefall").join("models")
    };
    assert_eq!(sm::models_root(&env), want);
    let mut env2 = env.clone();
    env2.insert("FREEFALL_MODELS_DIR".into(), "~/m".into());
    assert_eq!(sm::models_root(&env2), dir.path().join("m"));
    let m = sm::model("whisper:small").unwrap();
    assert_eq!(
        sm::model_dir(&env2, m),
        dir.path().join("m").join("whisper-small-quantized")
    );
    assert_eq!(sm::other_copies(&env).is_empty(), !cfg!(target_os = "macos"));
}

#[test]
fn strerror_drops_the_os_error_number() {
    let e = std::io::Error::from_raw_os_error(2);
    assert!(!sm::strerror(&e).contains("os error"), "{}", sm::strerror(&e));
}
