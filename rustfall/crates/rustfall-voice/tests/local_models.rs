//! Opt-in: the real models against what the Python brain hears in the voice
//! fixtures (tests/fixtures/speech_transcripts.json, written by
//! scripts/gen_speech_transcripts.py). Needs ONNX Runtime and the models:
//!
//!     RUSTFALL_SPEECH_TEST=1 FREEFALL_ONNXRUNTIME=/path/libonnxruntime.so \
//!         FREEFALL_MODELS_DIR=... cargo test -p rustfall-voice --test local_models
//!
//! ONNX Runtime does not give the same answer on every run for an unclear
//! recording (Python neither), so Whisper and Canary may differ on one file;
//! Parakeet's int8 model differs more, so it only has to run.

use std::path::Path;

use rustfall_config::ProcessEnv;
use rustfall_voice::local::{self, features};
use rustfall_voice::speech_models as sm;
use serde_json::Value;

#[test]
fn the_models_hear_what_the_python_brain_hears() {
    if std::env::var("RUSTFALL_SPEECH_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: set RUSTFALL_SPEECH_TEST=1 (see the top of this file)");
        return;
    }
    let want: Value = serde_json::from_str(include_str!("fixtures/speech_transcripts.json")).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for (spec, files) in want.as_object().unwrap() {
        let m = sm::model(spec).unwrap();
        if !sm::installed(&sm::model_dir(&ProcessEnv, m), m) {
            eprintln!("skipped {spec}: not downloaded");
            continue;
        }
        let mut same = 0;
        let files = files.as_object().unwrap();
        for (file, heard) in files {
            let bytes = std::fs::read(root.join(file)).unwrap();
            let (pcm, rate) = features::wav(&bytes).unwrap();
            let got = local::run(spec, Some((pcm, rate)), "", &ProcessEnv).unwrap();
            if got == heard.as_str().unwrap() {
                same += 1;
            } else {
                eprintln!("{spec} {file}: {got:?}, Python {heard}");
            }
        }
        eprintln!("{spec}: {same} of {} the same", files.len());
        if spec != "parakeet:v3" {
            assert!(same + 1 >= files.len(), "{spec}: {same} of {} the same", files.len());
        }
    }
}
