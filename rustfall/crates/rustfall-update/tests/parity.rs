//! Built-in updates against the Python updater: tests/fixtures/update.json
//! comes from scripts/gen_update_fixtures.py. Whole `check` and `download`
//! runs serve the fixture's feed from a fake GitHub on 127.0.0.1, as
//! tests/fake_github.py does for the Python tests.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine;
use rustfall_update::{Feed, Keys, UpdateError};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn fixture() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/update.json");
    let text = std::fs::read_to_string(p).unwrap().replace("\r\n", "\n");
    serde_json::from_str(&text).unwrap()
}

fn b64(v: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(v.as_str().unwrap())
        .unwrap()
}

/// `{"ok": ...}` or `{"error": "..."}` as the generator writes it.
fn outcome<T>(r: Result<T, UpdateError>, ok: impl FnOnce(T) -> Value) -> Value {
    match r {
        Ok(v) => json!({"ok": ok(v)}),
        Err(e) => json!({"error": e.0}),
    }
}

fn want(case: &Value) -> Value {
    match case.get("error") {
        Some(e) => json!({"error": e}),
        None => json!({"ok": case["ok"]}),
    }
}

#[test]
fn feed_constants_match() {
    let f = fixture();
    assert_eq!(f["repo"], rustfall_update::FEED_REPO);
    let real = Feed::default();
    assert_eq!(f["real_feed"]["releases_api"], real.releases_api());
    assert_eq!(f["real_feed"]["releases_page"], real.releases_page());
    assert_eq!(
        f["real_feed"]["asset_url"],
        real.asset_url("v1.2.3", "Freefall-macOS.dmg")
    );
    let shipped = rustfall_update::load_keys(&Keys::Shipped).unwrap();
    assert_eq!(json!(shipped.len()), f["shipped_keys"]);
}

#[test]
fn versions_tags_and_platforms_match() {
    let f = fixture();
    for case in f["versions"].as_array().unwrap() {
        let got = outcome(rustfall_update::parse_version(case["text"].as_str().unwrap()), |v| {
            json!([v.0, v.1, v.2])
        });
        assert_eq!(got, want(case), "{case}");
    }
    for (tag, v) in f["tags"].as_object().unwrap() {
        let got = rustfall_update::tag_version(tag).map(|v| json!([v.0, v.1, v.2]));
        assert_eq!(got.unwrap_or(Value::Null), *v, "{tag}");
    }
    for case in f["platforms"].as_array().unwrap() {
        let s = |i: usize| case[i].as_str().unwrap();
        assert_eq!(rustfall_update::platform_id(s(0), s(1)), s(2));
    }
}

#[test]
fn allowed_urls_and_the_loopback_feed_match() {
    let f = fixture();
    let loop_feed = Feed::loopback("http://127.0.0.1:4000", Keys::Shipped, rustfall_update::FEED_REPO).unwrap();
    for case in f["check_url"].as_array().unwrap() {
        let feed = if case["feed"] == "real" {
            Feed::default()
        } else {
            loop_feed.clone()
        };
        // "@" is written as {AT} in the fixture (the leak scan reads user:pw@host as an email).
        let url = case["url"].as_str().unwrap().replace("{AT}", "@");
        let got = outcome(feed.check_url(&url), |_| Value::Null);
        assert_eq!(got, want(case), "{case}");
    }
    for case in f["loopback"].as_array().unwrap() {
        let got = outcome(
            Feed::loopback(
                case["base"].as_str().unwrap(),
                Keys::Shipped,
                rustfall_update::FEED_REPO,
            ),
            |f| {
                json!({
                    "repo": f.repo, "api_base": f.api_base, "download_base": f.download_base,
                    "allowed": f.allowed, "scheme": f.scheme, "keys_file": null,
                })
            },
        );
        assert_eq!(got, want(case), "{case}");
    }
    // IPv6 loopback keeps its brackets (Python's feed would write http://::1:9).
    let v6 = Feed::loopback("http://[::1]:9", Keys::Shipped, rustfall_update::FEED_REPO).unwrap();
    assert_eq!(
        (v6.download_base.as_str(), v6.allowed[0].as_str()),
        ("http://[::1]:9", "[::1]:9")
    );
    v6.check_url("http://[::1]:9/x").unwrap();
    assert_eq!(Feed::from_env(|_| None).unwrap(), Feed::default());
    assert!(Feed::from_env(|k| (k == rustfall_update::TEST_FEED_ENV).then(|| "http://example.com:80".into())).is_err());
    let test = Feed::from_env(|k| (k == rustfall_update::TEST_FEED_ENV).then(|| "http://127.0.0.1:4000".into()));
    // The test feed still uses the shipped keys unless a test key file is named.
    assert_eq!(test.unwrap().keys, Keys::Shipped);
}

#[test]
fn key_files_and_signatures_match() {
    let f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("keys.json");
    for case in f["keys"].as_array().unwrap() {
        std::fs::write(&p, case["text"].as_str().unwrap()).unwrap();
        let got = outcome(rustfall_update::load_keys(&Keys::File(p.clone())), |keys| {
            json!(
                keys.iter()
                    .map(|k| base64::engine::general_purpose::STANDARD.encode(k))
                    .collect::<Vec<_>>()
            )
        });
        assert_eq!(got, want(case), "{case}");
    }
    assert_eq!(
        rustfall_update::load_keys(&Keys::File(dir.path().join("missing.json"))).unwrap(),
        Vec::<[u8; 32]>::new()
    );
    for case in f["signatures"].as_array().unwrap() {
        let keys: Vec<[u8; 32]> = case["keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| <[u8; 32]>::try_from(b64(k).as_slice()).unwrap())
            .collect();
        let got = outcome(
            rustfall_update::verify_signature(&b64(&case["manifest"]), &b64(&case["sig"]), &keys),
            |_| Value::Null,
        );
        assert_eq!(got, want(case), "{case}");
    }
}

#[test]
fn the_manifest_schema_is_as_strict() {
    let f = fixture();
    for case in f["manifests"].as_array().unwrap() {
        let got = outcome(rustfall_update::parse_manifest(&b64(&case["raw"])), |m| {
            json!({
                "version": m.version, "tag": m.tag, "published": m.published, "notes_url": m.notes_url,
                "assets": m.assets.iter().map(|a| json!({
                    "platform": a.platform, "name": a.name, "sha256": a.sha256, "size": a.size,
                    "team_id": a.team_id, "publisher": a.publisher,
                })).collect::<Vec<_>>(),
            })
        });
        assert_eq!(got, want(case), "{}", String::from_utf8_lossy(&b64(&case["raw"])));
    }
    for case in f["pick"].as_array().unwrap() {
        let c = &case["current"];
        let current = (
            c[0].as_u64().unwrap() as u32,
            c[1].as_u64().unwrap() as u32,
            c[2].as_u64().unwrap() as u32,
        );
        let got = rustfall_update::pick_release(&case["releases"], current).map(|r| r["tag_name"].clone());
        assert_eq!(got.unwrap_or(Value::Null), case["tag"], "{case}");
    }
}

// --------------------------------------------------------- a fake GitHub

#[derive(Default)]
struct Seen {
    paths: Vec<String>,
    headers: Vec<String>,
}

/// Serves `files` ("v0.3.0/name" and "releases.json") like
/// tests/fake_github.py; `redirects` maps a file name to a Location.
async fn fake_github(
    files: BTreeMap<String, Vec<u8>>,
    redirects: BTreeMap<String, String>,
) -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (files, seen2, base2) = (Arc::new(files), seen.clone(), base.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let (files, seen, base) = (files.clone(), seen2.clone(), base2.clone());
            let redirects = redirects.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&head).to_string();
                let mut lines = text.lines();
                let path = lines.next().unwrap_or("").split(' ').nth(1).unwrap_or("").to_string();
                {
                    let mut seen = seen.lock().unwrap();
                    seen.paths.push(path.clone());
                    for l in lines.filter(|l| !l.is_empty()) {
                        let name = l.split(':').next().unwrap_or("").trim().to_lowercase();
                        if !seen.headers.contains(&name) {
                            seen.headers.push(name);
                        }
                    }
                }
                let route = path.split('?').next().unwrap_or("");
                let repo = rustfall_update::FEED_REPO;
                let reply = |code: u16, extra: String, body: &[u8]| {
                    let mut r = format!(
                        "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                        body.len()
                    )
                    .into_bytes();
                    r.extend_from_slice(body);
                    r
                };
                let out = if route == format!("/api/repos/{repo}/releases") {
                    reply(
                        200,
                        String::new(),
                        files.get("releases.json").map_or(b"[]".as_slice(), Vec::as_slice),
                    )
                } else if let Some(rest) = route.strip_prefix(&format!("/{repo}/releases/download/")) {
                    let (tag, name) = rest.split_once('/').unwrap_or((rest, ""));
                    if let Some(loc) = redirects.get(name) {
                        reply(302, format!("Location: {}\r\n", loc.replace("{BASE}", &base)), b"")
                    } else if let Some(body) = files.get(&format!("{tag}/{name}")) {
                        reply(200, String::new(), body)
                    } else {
                        reply(404, String::new(), b"not found")
                    }
                } else {
                    reply(404, String::new(), b"not found")
                };
                let _ = s.write_all(&out).await;
                let _ = s.shutdown().await;
            });
        }
    });
    (base, seen)
}

fn replace_in(v: &Value, from: &str, to: &str) -> Value {
    serde_json::from_str(&v.to_string().replace(from, to)).unwrap()
}

#[tokio::test]
async fn whole_check_and_download_runs_match_python() {
    let f = fixture();
    for case in f["scenarios"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let files: BTreeMap<String, Vec<u8>> = case["feed"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), b64(v)))
            .collect();
        let redirects: BTreeMap<String, String> = case["redirects"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        let (base, seen) = fake_github(files, redirects).await;
        let tmp = tempfile::tempdir().unwrap();
        let keys_path = tmp.path().join("keys.json");
        if let Some(keys) = case["keys"].as_array() {
            let entries: Vec<Value> = keys
                .iter()
                .enumerate()
                .map(|(i, k)| json!({"id": format!("test-{i}"), "ed25519": k}))
                .collect();
            std::fs::write(&keys_path, json!({"schema": 1, "keys": entries}).to_string()).unwrap();
        }
        let feed = Feed::loopback(&base, Keys::File(keys_path), rustfall_update::FEED_REPO).unwrap();
        let (current, platform) = (case["current"].as_str().unwrap(), case["platform"].as_str().unwrap());
        let dl = tmp.path().join("dl");
        let got: Result<Map<String, Value>, UpdateError> = if case["cmd"] == "check" {
            rustfall_update::check(current, platform, &feed).await
        } else {
            rustfall_update::download(current, &dl, platform, &feed, None).await
        };
        let got = outcome(got, Value::Object);
        let got = replace_in(&got, &base, "{BASE}");
        let dir = serde_json::to_string(&dl.to_string_lossy()).unwrap();
        let got = replace_in(&got, &dir[1..dir.len() - 1], "{DIR}");
        // The fixture was written on a POSIX system: {DIR}/name.
        let got = replace_in(&got, "{DIR}\\\\", "{DIR}/");
        assert_eq!(got, want(case), "{name}");
        let seen = seen.lock().unwrap();
        assert_eq!(json!(seen.paths), case["requests"], "{name}: requests");
        let mut headers = seen.headers.clone();
        headers.sort();
        assert_eq!(json!(headers), case["headers"], "{name}: headers");
        let files = Path::new(&dl).exists().then(|| {
            let mut names: Vec<String> = std::fs::read_dir(&dl)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        });
        assert_eq!(json!(files), case["files"], "{name}: files");
    }
}

#[tokio::test]
async fn the_command_prints_sorted_json_and_fails_with_exit_1() {
    let f = fixture();
    let case = f["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "download")
        .unwrap();
    let files = case["feed"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), b64(v)))
        .collect();
    let (base, _) = fake_github(files, BTreeMap::new()).await;
    let tmp = tempfile::tempdir().unwrap();
    let keys_path = tmp.path().join("keys.json");
    let key = &case["keys"][0];
    std::fs::write(
        &keys_path,
        json!({"schema": 1, "keys": [{"id": "t", "ed25519": key}]}).to_string(),
    )
    .unwrap();
    let feed = || Feed::loopback(&base, Keys::File(keys_path.clone()), rustfall_update::FEED_REPO);

    let args = rustfall_update::Args {
        cmd: "check".into(),
        json: true,
        current: Some("0.2.0".into()),
        platform: Some("macos-arm64".into()),
        ..Default::default()
    };
    let out = rustfall_update::run(&args, feed(), "0.1.0").await;
    let text = rustfall_update::render(&out, true);
    assert!(
        text.starts_with("{\"asset\": {\"name\": \"Freefall-macOS.dmg\", \"publisher\": null, \"sha256\": "),
        "{text}"
    );
    assert!(!rustfall_update::failed(&out));
    assert_eq!(
        rustfall_update::render(&out, false),
        format!(
            "Freefall 0.3.0 is available (you have 0.2.0). Notes: {base}/walidboulanouar/freefall/releases/tag/v0.3.0"
        )
    );

    let to = tmp.path().join("dl ü");
    let args = rustfall_update::Args {
        cmd: "download".into(),
        to: Some(to.clone()),
        ..args
    };
    let out = rustfall_update::run(&args, feed(), "0.1.0").await;
    let path = to.join("Freefall-macOS.dmg");
    assert_eq!(
        rustfall_update::render(&out, false),
        format!("Freefall 0.3.0 downloaded and verified: {}", path.display())
    );
    assert!(rustfall_update::render(&out, true).contains("\"path\": \""));
    assert!(path.exists());

    let args = rustfall_update::Args {
        cmd: "check".into(),
        current: Some("0.2".into()),
        ..Default::default()
    };
    let out = rustfall_update::run(&args, feed(), "0.1.0").await;
    assert!(rustfall_update::failed(&out));
    assert_eq!(
        rustfall_update::render(&out, true),
        "{\"current\": \"0.2\", \"error\": \"'0.2' is not a version like 1.2.3.\", \"releases_url\": \
         \"https://github.com/walidboulanouar/freefall/releases\", \"status\": \"error\"}"
    );
}

#[tokio::test]
async fn a_silent_server_times_out() {
    // Accepts and never answers: the read deadline ends the check.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            held.push(s);
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let keys_path = tmp.path().join("keys.json");
    let f = fixture();
    let key = &f["scenarios"][0]["keys"][0];
    std::fs::write(
        &keys_path,
        json!({"schema": 1, "keys": [{"id": "t", "ed25519": key}]}).to_string(),
    )
    .unwrap();
    let feed = Feed::loopback(&base, Keys::File(keys_path), rustfall_update::FEED_REPO).unwrap();
    let started = std::time::Instant::now();
    let e = rustfall_update::check("0.2.0", "macos-arm64", &feed).await.unwrap_err();
    assert_eq!(
        e.0,
        "GitHub did not answer within 10 seconds. Check your connection and try again."
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}
