//! Transcribe WAV files (16-bit mono) with an on-device speech model:
//!
//!     FREEFALL_ONNXRUNTIME=/path/libonnxruntime.so FREEFALL_MODELS_DIR=... \
//!         cargo run --example transcribe -p rustfall-voice -- whisper:small a.wav b.wav

use rustfall_config::ProcessEnv;
use rustfall_voice::local;

fn main() {
    let mut args = std::env::args().skip(1);
    let spec = args.next().expect("model spec");
    for path in args {
        let bytes = std::fs::read(&path).expect("read");
        let (pcm, rate) = local::features::wav(&bytes).expect("a 16-bit mono WAV file");
        let start = std::time::Instant::now();
        let out = local::run(&spec, Some((pcm, rate)), "", &ProcessEnv);
        println!("{path} {out:?} {:.2}s", start.elapsed().as_secs_f64());
    }
}
