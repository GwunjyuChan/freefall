//! `rustfall replay` against `freefall replay` (fixtures/replay.json, from
//! scripts/gen_replay_fixtures.py): the same run logs print the same lines
//! and exit with the same code.

use std::fs::File;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn replay_prints_like_python() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/replay.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(cases.len() >= 10);
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        // The OS words its own errors.
        if cfg!(windows) && name == "missing file" {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        for f in case["files"].as_array().unwrap() {
            let p = dir.path().join(f["name"].as_str().unwrap());
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, unhex(f["hex"].as_str().unwrap())).unwrap();
            let t = UNIX_EPOCH + Duration::from_secs(f["mtime"].as_u64().unwrap());
            File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        let out = Command::new(env!("CARGO_BIN_EXE_rustfall"))
            .args(["--lang", "en", "replay", case["arg"].as_str().unwrap()])
            .current_dir(dir.path())
            .output()
            .unwrap();
        // Python's print writes \n; Windows paths use \ in both.
        let norm = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n").replace('\\', "/");
        assert_eq!(norm(&out.stdout), case["stdout"].as_str().unwrap(), "{name}: stdout");
        assert_eq!(norm(&out.stderr), case["stderr"].as_str().unwrap(), "{name}: stderr");
        assert_eq!(
            out.status.code(),
            case["code"].as_i64().map(|c| c as i32),
            "{name}: exit code"
        );
    }
}
