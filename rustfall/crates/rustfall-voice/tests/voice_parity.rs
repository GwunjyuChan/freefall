//! Push to talk against the Python brain: silence, transcript cleaning, stop
//! words, resampling, WAV, local URLs, request fields and spec names.
//! Fixtures come from `scripts/gen_voice_fixtures.py`.

use std::collections::BTreeMap;

use rustfall_config::Config;
use rustfall_voice::stt::{
    GeminiTranscription, OpenAiTranscription, Stt, loopback_url, make_stt, pcm_to_wav, resample,
};
use rustfall_voice::utterance::{clean_transcript, heard_speech, is_stop, rms_dbfs};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/voice.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn transcripts_and_stop_words_read_the_same() {
    let f = fixtures();
    let mut bad = Vec::new();
    for c in f["utterance"]["clean"].as_array().unwrap() {
        let t = c["text"].as_str().unwrap();
        if json!(clean_transcript(t)) != c["out"] {
            bad.push(format!(
                "clean {t:?}: python {} rust {:?}",
                c["out"],
                clean_transcript(t)
            ));
        }
    }
    for c in f["utterance"]["stop"].as_array().unwrap() {
        let t = c["text"].as_str().unwrap();
        if json!(is_stop(t)) != c["out"] {
            bad.push(format!("is_stop {t:?}: python {}", c["out"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn loudness_silence_resampling_and_wav_match() {
    let f = fixtures();
    let a = &f["audio"];
    for c in a["pcm"].as_array().unwrap() {
        let pcm = unhex(c["pcm"].as_str().unwrap());
        let rate = c["rate"].as_u64().unwrap() as u32;
        let want = c["rms"].as_f64().unwrap();
        assert!((rms_dbfs(&pcm) - want).abs() < 1e-9, "{} vs {want}", rms_dbfs(&pcm));
        assert_eq!(json!(heard_speech(&pcm, rate)), c["heard"], "{rate} {}", pcm.len());
    }
    for c in a["resample"].as_array().unwrap() {
        let pcm = unhex(c["pcm"].as_str().unwrap());
        let (src, dst) = (c["src"].as_u64().unwrap() as u32, c["dst"].as_u64().unwrap() as u32);
        assert_eq!(
            hex(&resample(&pcm, src, dst)),
            c["out"].as_str().unwrap(),
            "{src}->{dst} {}",
            pcm.len()
        );
    }
    for c in a["wav"].as_array().unwrap() {
        let pcm = unhex(c["pcm"].as_str().unwrap());
        assert_eq!(
            hex(&pcm_to_wav(&pcm, c["rate"].as_u64().unwrap() as u32)),
            c["out"].as_str().unwrap()
        );
    }
}

#[test]
fn local_urls_requests_and_specs_match() {
    let f = fixtures();
    for c in f["loopback"].as_array().unwrap() {
        let url = c["url"].as_str().unwrap();
        match loopback_url(url) {
            Ok(u) => assert_eq!(json!(u), c["ok"], "{url}"),
            Err(e) => assert_eq!(json!(e.to_string()), c["error"], "{url}"),
        }
    }
    for c in f["requests"]["openai"].as_array().unwrap() {
        let lang = c["language"].as_str().unwrap();
        let t = OpenAiTranscription::new(
            "gpt-4o-mini-transcribe",
            Some("k".into()),
            "https://api.example.com/v1",
            "openai",
            lang,
        );
        let form: serde_json::Map<String, Value> = t.form().into_iter().map(|(k, v)| (k, json!(v))).collect();
        assert_eq!(Value::Object(form), c["form"], "{lang}");
    }
    for c in f["requests"]["gemini"].as_array().unwrap() {
        let g = match c["language"].as_str() {
            Some(lang) => GeminiTranscription::new("models/gemini-x", Some("k".into()), "https://g.example.com", lang),
            None => GeminiTranscription::new("", Some("k".into()), "https://g.example.com", ""),
        };
        assert_eq!(json!(g.model), c["model"]);
        assert_eq!(json!(g.prompt()), c["prompt"]);
    }
    let cfg = Config {
        stt_language: "es".into(),
        ..Config::default()
    };
    let env = BTreeMap::<String, String>::new();
    for c in f["specs"].as_array().unwrap() {
        let s = make_stt(c["spec"].as_str().unwrap(), &cfg, &env).unwrap();
        assert_eq!(json!(s.name()), c["name"], "{c}");
        assert_eq!(json!(s.key_missing()), c["key_missing"], "{c}");
    }
}
