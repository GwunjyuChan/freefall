//! Model catalogs against the Python brain's answers
//! (fixtures/catalog.json, written by scripts/gen_catalog_fixtures.py):
//! parsing, the cache file, whole load runs against a loopback server, and
//! what `models --provider openrouter|vercel` prints.

use std::collections::BTreeMap;
use std::path::Path;

use rustfall_config::Config;
use rustfall_config::i18n::Lang;
use rustfall_llm::catalog::{self, Catalog, Model};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn fixtures() -> Value {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/catalog.json"))
        .unwrap()
        .replace("\r\n", "\n");
    serde_json::from_str(&text).unwrap()
}

fn rows(models: &[Model]) -> Value {
    Value::Array(
        models
            .iter()
            .map(|m| {
                json!({"id": m.id, "name": m.name, "vision": m.vision, "tools": m.tools,
                       "context": m.context, "tested": m.tested})
            })
            .collect(),
    )
}

fn model(v: &Value) -> Model {
    Model {
        id: v["id"].as_str().unwrap().into(),
        name: v["name"].as_str().unwrap().into(),
        vision: v["vision"].as_bool().unwrap(),
        tools: v["tools"].as_bool().unwrap(),
        context: v["context"].as_i64().unwrap(),
        tested: v["tested"].as_bool().unwrap(),
    }
}

/// Numbers compared as f64 (Python keeps 5000 an int, Rust writes 5000.0).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn constants_match() {
    let f = fixtures();
    assert_eq!(f["ttl_s"].as_f64().unwrap(), catalog::TTL_S);
    assert_eq!(f["user_agent"], catalog::USER_AGENT);
}

#[test]
fn parses_like_python() {
    for case in fixtures()["parse"].as_array().unwrap() {
        let got = catalog::parse(case["vendor"].as_str().unwrap(), &case["body"]);
        match (&case.get("models"), got) {
            (Some(want), Ok(models)) => assert_eq!(&rows(&models), *want, "{case}"),
            (None, Err(e)) => assert_eq!(e.0, case["error"].as_str().unwrap(), "{case}"),
            (_, got) => panic!("{case}: got {got:?}"),
        }
    }
}

#[test]
fn reads_the_cache_like_python() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.json");
    for case in fixtures()["cache"].as_array().unwrap() {
        std::fs::write(&path, case["file"].as_str().unwrap()).unwrap();
        let got = catalog::read_cache(&path).map(|(at, models)| json!({"fetched_at": at, "models": rows(&models)}));
        let want = &case["read"];
        match got {
            None => assert!(want.is_null(), "{case}"),
            Some(g) => assert!(same(&g, want), "{case}: got {g}"),
        }
    }
}

#[test]
fn dates_like_python() {
    for case in fixtures()["dates"].as_array().unwrap() {
        assert_eq!(
            catalog::utc_minute(case["fetched_at"].as_f64().unwrap()),
            case["date"],
            "{case}"
        );
    }
}

/// A server that answers one request with `status` and `body`.
async fn answer_once(status: u16, body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut tmp).await.unwrap();
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let head = String::from_utf8_lossy(&buf).to_lowercase();
        assert!(head.starts_with("get /models "), "{head}");
        assert!(head.contains("user-agent: freefall-catalog/1"), "{head}");
        assert!(!head.contains("authorization"), "{head}");
        let location = if (300..400).contains(&status) {
            format!("location: http://{addr}/elsewhere\r\n")
        } else {
            String::new()
        };
        let reply = format!(
            "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n{location}connection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(reply.as_bytes()).await.unwrap();
        sock.shutdown().await.ok();
    });
    format!("http://{addr}")
}

/// A loopback address nothing listens on.
async fn refused() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

#[tokio::test]
async fn loads_like_python() {
    let f = fixtures();
    let tested = f["tested"].to_string();
    for run in f["runs"].as_array().unwrap() {
        let name = run["name"].as_str().unwrap();
        let vendor = run["vendor"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Config::default()
        };
        let path = catalog::cache_path(dir.path(), vendor);
        if let Some(text) = run["cached"].as_str() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
        }
        for step in run["steps"].as_array().unwrap() {
            let base = match &step["reply"] {
                Value::Object(r) => {
                    answer_once(r["status"].as_u64().unwrap() as u16, r["body"].as_str().unwrap().into()).await
                }
                // "refused", or no fetch expected (a fetch would fail and show).
                _ => refused().await,
            };
            let mut env = BTreeMap::new();
            env.insert(format!("FREEFALL_{}_BASE_URL", vendor.to_uppercase()), base);
            let got = catalog::load(
                vendor,
                &cfg,
                &env,
                step["refresh"].as_bool().unwrap(),
                step["now"].as_f64().unwrap(),
                &tested,
            )
            .await;
            let got = match got {
                Ok(cat) => json!({"source": cat.source, "fetched_at": cat.fetched_at, "date": cat.date(),
                                  "models": rows(&cat.models)}),
                Err(e) => json!({"error": e.0}),
            };
            let want: Value = serde_json::from_str(
                &step["result"]
                    .to_string()
                    .replace("openrouter.ai", "127.0.0.1")
                    .replace("ai-gateway.vercel.sh", "127.0.0.1"),
            )
            .unwrap();
            assert!(same(&got, &want), "{name}: got {got}, want {want}");
            let saved = std::fs::read_to_string(&path)
                .ok()
                .map(|t| serde_json::from_str::<Value>(&t).unwrap());
            match saved {
                None => assert!(step["cache"].is_null(), "{name}: no cache file"),
                Some(s) => assert!(same(&s, &step["cache"]), "{name}: cache {s}"),
            }
        }
    }
}

#[test]
fn prints_like_python() {
    let f = fixtures();
    let oc = &f["output_catalog"];
    let cat = Catalog {
        vendor: "openrouter".into(),
        models: oc["models"].as_array().unwrap().iter().map(model).collect(),
        fetched_at: oc["fetched_at"].as_f64().unwrap(),
        source: oc["source"].as_str().unwrap().into(),
    };
    for case in f["output"].as_array().unwrap() {
        assert_eq!(case["code"], 0);
        let got = catalog::render(
            &cat,
            case["vision"].as_bool().unwrap(),
            case["tools"].as_bool().unwrap(),
            case["json"].as_bool().unwrap(),
            Lang::En,
        );
        assert_eq!(got, case["stdout"].as_str().unwrap(), "{case}");
    }
}

#[test]
fn prints_in_chinese() {
    let cat = Catalog {
        vendor: "vercel".into(),
        models: vec![Model {
            id: "a/b".into(),
            name: "B".into(),
            vision: true,
            tools: true,
            context: 1,
            tested: true,
        }],
        fetched_at: 0.0,
        source: "stale cache (network failed: ConnectError)".into(),
    };
    let text = catalog::render(&cat, true, false, false, Lang::Zh);
    assert!(
        text.starts_with(
            "vercel 模型（能看图）：1 / 1（目录时间 1970-01-01 00:00 UTC，过期的缓存（联网失败：ConnectError））\n"
        ),
        "{text}"
    );
    assert!(text.contains("已用 Freefall 测试"), "{text}");
    assert!(
        text.ends_with("Freefall 两样都需要：freefall models --provider vercel --vision --tools\n"),
        "{text}"
    );
    // JSON stays the same in every language.
    assert_eq!(
        catalog::render(&cat, true, true, true, Lang::Zh),
        catalog::render(&cat, true, true, true, Lang::En)
    );
}

#[test]
fn shipped_tested_list_parses() {
    let v: Value = serde_json::from_str(catalog::builtin_tested()).unwrap();
    for vendor in catalog::VENDORS {
        assert!(v["models"][vendor].is_array(), "{vendor}");
    }
}
