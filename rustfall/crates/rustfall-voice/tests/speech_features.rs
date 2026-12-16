//! The features, resampling and language choice of on-device speech against
//! onnx-asr's NumPy preprocessors and local_speech.py
//! (tests/fixtures/speech_features.json, scripts/gen_speech_fixtures.py).

use std::collections::BTreeMap;

use rustfall_voice::local::{self, features};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/speech_features.json")).unwrap()
}

fn floats(v: &Value) -> Vec<f32> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap() as f32)
        .collect()
}

/// Largest difference, relative to the largest value.
fn close(got: &[f32], want: &[f32], tol: f32, what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    let scale = want.iter().fold(1f32, |a, b| a.max(b.abs()));
    let (i, d) = got
        .iter()
        .zip(want)
        .map(|(g, w)| (g - w).abs())
        .enumerate()
        .fold((0, 0f32), |a, (i, d)| if d > a.1 { (i, d) } else { a });
    assert!(d <= tol * scale, "{what}: off by {d} at {i}: {} vs {}", got[i], want[i]);
}

#[test]
fn nemo_features_match_onnx_asr() {
    let f = fixture();
    let wave = floats(&f["features"]["wave"]);
    let want = &f["features"]["nemo128"];
    let got = features::nemo(&wave, features::fbank("nemo128").unwrap());
    assert_eq!(
        [1, got.mels, got.frames],
        [1, 128, want["shape"][2].as_u64().unwrap() as usize]
    );
    assert_eq!(got.len as u64, want["lens"].as_u64().unwrap());
    close(&got.data, &floats(&want["values"]), 2e-5, "nemo128");
}

#[test]
fn whisper_features_match_onnx_asr() {
    let f = fixture();
    let wave = floats(&f["features"]["wave"]);
    for name in ["whisper80", "whisper128"] {
        let want = &f["features"][name];
        let got = features::whisper(&wave, features::fbank(name).unwrap());
        assert_eq!(got.frames as u64, want["shape"][2].as_u64().unwrap());
        assert_eq!(got.len as u64, want["lens"].as_u64().unwrap());
        let head: Vec<f32> = (0..got.mels)
            .flat_map(|m| got.data[m * got.frames..m * got.frames + 40].to_vec())
            .collect();
        close(&head, &floats(&want["head"]), 1e-6, name);
        let last: Vec<f32> = (0..got.mels)
            .map(|m| got.data[m * got.frames + got.frames - 1])
            .collect();
        close(&last, &floats(&want["last"]), 1e-6, name);
    }
}

#[test]
fn resampling_matches_local_speech() {
    for case in fixture()["resampling"].as_array().unwrap() {
        let pcm: Vec<u8> = case["pcm"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|v| (v.as_i64().unwrap() as i16).to_le_bytes())
            .collect();
        let rate = case["rate"].as_u64().unwrap() as u32;
        assert_eq!(features::to_wave(&pcm, rate), floats(&case["wave"]), "{rate}");
    }
}

#[test]
fn the_language_follows_the_user() {
    let supported: Vec<String> = ["en", "de", "es", "fr"].iter().map(|s| s.to_string()).collect();
    for case in fixture()["languages"].as_array().unwrap() {
        let env: BTreeMap<String, String> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        assert_eq!(
            local::language(&supported, &env),
            case["language"].as_str().unwrap(),
            "{env:?}"
        );
    }
}
