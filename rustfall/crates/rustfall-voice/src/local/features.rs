//! Audio to model features: ports of onnx-asr's NumPy preprocessors (what
//! the Python brain uses on the CPU). The mel filter banks are onnx-asr's
//! own (`speech_fbanks.json`, written by `scripts/gen_speech_fixtures.py`).
//!
//! Sums and the FFT run in f64 where NumPy mixes f32 and f64, so values
//! match to float rounding, not bit for bit.

use std::collections::HashMap;
use std::sync::OnceLock;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde_json::Value;

const HOP: usize = 160;

/// A dense `[bins][mels]` filter bank.
pub struct Fbank {
    pub bins: usize,
    pub mels: usize,
    pub data: Vec<f32>,
}

pub fn fbank(name: &str) -> Option<&'static Fbank> {
    static BANKS: OnceLock<HashMap<String, Fbank>> = OnceLock::new();
    BANKS
        .get_or_init(|| {
            let v: Value = serde_json::from_str(include_str!("../speech_fbanks.json")).expect("speech_fbanks.json");
            let mut out = HashMap::new();
            for (name, b) in v.as_object().expect("banks") {
                let bins = b["shape"][0].as_u64().expect("bins") as usize;
                let mels = b["shape"][1].as_u64().expect("mels") as usize;
                let mut data = vec![0f32; bins * mels];
                for e in b["entries"].as_array().expect("entries") {
                    let (r, c) = (e[0].as_u64().unwrap() as usize, e[1].as_u64().unwrap() as usize);
                    data[r * mels + c] = e[2].as_f64().unwrap() as f32;
                }
                out.insert(name.clone(), Fbank { bins, mels, data });
            }
            out
        })
        .get(name)
}

/// Features `[mels][frames]` (row-major) and how many frames are real.
pub struct Features {
    pub mels: usize,
    pub frames: usize,
    pub len: usize,
    pub data: Vec<f32>,
}

/// NumPy's `np.hanning(n)` (symmetric).
fn hanning(n: usize) -> Vec<f64> {
    if n == 1 {
        return vec![1.0];
    }
    (0..n)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos())
        .collect()
}

/// |rfft(frame)|² as f32, one row per frame, `n / 2 + 1` bins.
fn power(frames: &[Vec<f64>], n: usize) -> Vec<Vec<f32>> {
    let fft = FftPlanner::<f64>::new().plan_fft_forward(n);
    let mut buf = vec![Complex::new(0.0, 0.0); n];
    frames
        .iter()
        .map(|f| {
            for (b, x) in buf.iter_mut().zip(f) {
                *b = Complex::new(*x, 0.0);
            }
            fft.process(&mut buf);
            buf[..n / 2 + 1]
                .iter()
                .map(|c| {
                    let a = c.norm() as f32;
                    a * a
                })
                .collect()
        })
        .collect()
}

/// `spectrum @ bank`: one row of mel energies per frame.
fn mel(spectrum: &[Vec<f32>], bank: &Fbank, bins: usize) -> Vec<Vec<f32>> {
    spectrum
        .iter()
        .map(|row| {
            let mut out = vec![0f64; bank.mels];
            for (k, &p) in row.iter().take(bins).enumerate() {
                if p == 0.0 {
                    continue;
                }
                let w = &bank.data[k * bank.mels..(k + 1) * bank.mels];
                for (o, &c) in out.iter_mut().zip(w) {
                    *o += f64::from(p) * f64::from(c);
                }
            }
            out.into_iter().map(|v| v as f32).collect()
        })
        .collect()
}

/// NeMo's log-mel features, normalized per feature (`NemoPreprocessorNumpy`).
pub fn nemo(wave: &[f32], bank: &Fbank) -> Features {
    const N_FFT: usize = 512;
    const WIN: usize = 400;
    let n = wave.len();
    // Pre-emphasis, then n_fft / 2 zeros on each side.
    let mut x = vec![0f32; n + N_FFT];
    for i in 0..n {
        let prev = if i == 0 { 0.0 } else { wave[i - 1] };
        x[N_FFT / 2 + i] = wave[i] - 0.97f32 * prev;
    }
    let pad = (N_FFT - WIN) / 2;
    let mut window = vec![0f64; N_FFT];
    window[pad..pad + WIN].copy_from_slice(&hanning(WIN));
    let frames = n / HOP + 1;
    let windows: Vec<Vec<f64>> = (0..frames)
        .map(|f| {
            x[f * HOP..f * HOP + N_FFT]
                .iter()
                .zip(&window)
                .map(|(s, w)| f64::from(*s) * w)
                .collect()
        })
        .collect();
    let logmel: Vec<Vec<f32>> = mel(&power(&windows, N_FFT), bank, N_FFT / 2 + 1)
        .into_iter()
        .map(|row| row.into_iter().map(|v| (v + 2f32.powi(-24)).ln()).collect())
        .collect();
    let len = n / HOP;
    let mels = bank.mels;
    let mut data = vec![0f32; mels * frames];
    for m in 0..mels {
        let real = || logmel[..len.min(frames)].iter().map(|r| f64::from(r[m]));
        let mean = (real().sum::<f64>() / len as f64) as f32;
        let var = (real().map(|v| (v - f64::from(mean)).powi(2)).sum::<f64>() / (len as f64 - 1.0)) as f32;
        let std = var.sqrt() + 1e-5;
        for (f, row) in logmel.iter().enumerate().take(len.min(frames)) {
            data[m * frames + f] = (row[m] - mean) / std;
        }
    }
    Features {
        mels,
        frames,
        len,
        data,
    }
}

/// Whisper's log-mel features over a 30 s window (`WhisperPreprocessorNumpy`).
pub fn whisper(wave: &[f32], bank: &Fbank) -> Features {
    const N_FFT: usize = 400;
    const CHUNK: usize = 30 * 16_000;
    let mut x = vec![0f32; CHUNK + N_FFT];
    let take = wave.len().min(CHUNK);
    x[N_FFT / 2..N_FFT / 2 + take].copy_from_slice(&wave[..take]);
    // Reflect padding: x[1..=200] mirrored before, x[-201..-1] after.
    for i in 0..N_FFT / 2 {
        x[N_FFT / 2 - 1 - i] = x[N_FFT / 2 + 1 + i];
        x[N_FFT / 2 + CHUNK + i] = x[N_FFT / 2 + CHUNK - 2 - i];
    }
    let window: Vec<f32> = hanning(N_FFT + 1)[..N_FFT].iter().map(|v| *v as f32).collect();
    let frames = CHUNK / HOP;
    let windows: Vec<Vec<f64>> = (0..frames)
        .map(|f| {
            x[f * HOP..f * HOP + N_FFT]
                .iter()
                .zip(&window)
                .map(|(s, w)| f64::from(s * w))
                .collect()
        })
        .collect();
    let logmel: Vec<Vec<f32>> = mel(&power(&windows, N_FFT), bank, N_FFT / 2 + 1)
        .into_iter()
        .map(|row| row.into_iter().map(|v| v.max(1e-10).log10()).collect())
        .collect();
    let top = logmel.iter().flatten().fold(f32::NEG_INFINITY, |a, &b| a.max(b));
    let mels = bank.mels;
    let mut data = vec![0f32; mels * frames];
    for (f, row) in logmel.iter().enumerate() {
        for (m, v) in row.iter().enumerate() {
            data[m * frames + f] = (v.max(top - 8.0) + 4.0) / 4.0;
        }
    }
    Features {
        mels,
        frames,
        len: frames,
        data,
    }
}

/// PCM16 at `rate` to 16 kHz float32 by linear interpolation, as
/// `local_speech.Model.transcribe` does with `np.interp`.
pub fn to_wave(pcm: &[u8], rate: u32) -> Vec<f32> {
    let wave: Vec<f32> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
    if rate == 16_000 || wave.is_empty() {
        return wave;
    }
    let n = (wave.len() as f64 * 16_000.0 / f64::from(rate)) as usize;
    let step = f64::from(rate) / 16_000.0;
    (0..n)
        .map(|i| {
            let at = i as f64 * step;
            let j = at.floor() as usize;
            let v = if j + 1 >= wave.len() {
                f64::from(wave[wave.len() - 1])
            } else {
                let (a, b) = (f64::from(wave[j]), f64::from(wave[j + 1]));
                (b - a) * (at - j as f64) + a
            };
            v as f32
        })
        .collect()
}

/// The 16-bit samples and rate of a RIFF WAV file (walks the chunks to "data").
pub fn wav(b: &[u8]) -> Option<(&[u8], u32)> {
    if b.get(..4)? != b"RIFF" || b.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut rate) = (12, None);
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let len = u32::from_le_bytes(b[at + 4..at + 8].try_into().ok()?) as usize;
        let body = b.get(at + 8..(at + 8 + len).min(b.len()))?;
        match id {
            b"fmt " => rate = Some(u32::from_le_bytes(body.get(4..8)?.try_into().ok()?)),
            b"data" => return Some((body, rate?)),
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    None
}
