//! Push to talk, the pure part: microphone samples (any rate, f32) become
//! the brain's audio format, PCM16 24 kHz mono little endian in 40 ms chunks,
//! as the Swift app sends them. Also the input level for the overlay meter.
//!
//! The microphone itself is in `mac::mic`; this runs on its audio thread.

/// The brain's audio rate.
pub const RATE: u32 = 24_000;
/// 40 ms at 24 kHz.
pub const CHUNK_SAMPLES: usize = 960;

/// Linear-interpolation resampler that carries its state across buffers, so
/// a stream cut into any buffers gives the same output.
#[derive(Debug, Clone)]
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Where the next output sample falls in `buf`.
    pos: f64,
    buf: Vec<f32>,
}

impl Resampler {
    pub fn new(input_rate: f64) -> Resampler {
        let rate = if input_rate.is_finite() && input_rate > 0.0 {
            input_rate
        } else {
            f64::from(RATE)
        };
        Resampler {
            step: rate / f64::from(RATE),
            pos: 0.0,
            buf: Vec::new(),
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<i16>) {
        self.buf.extend_from_slice(input);
        while self.pos + 1.0 < self.buf.len() as f64 {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            let v = self.buf[i] + (self.buf[i + 1] - self.buf[i]) * frac;
            out.push(to_i16(v));
            self.pos += self.step;
        }
        let keep = (self.pos as usize).min(self.buf.len());
        self.buf.drain(..keep);
        self.pos -= keep as f64;
    }
}

pub fn to_i16(v: f32) -> i16 {
    let v = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
    (v * 32767.0).round() as i16
}

/// Cuts samples into 40 ms chunks of little-endian bytes.
#[derive(Debug, Clone, Default)]
pub struct Chunker {
    pending: Vec<i16>,
}

impl Chunker {
    pub fn push(&mut self, samples: &[i16]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::new();
        while self.pending.len() >= CHUNK_SAMPLES {
            let rest = self.pending.split_off(CHUNK_SAMPLES);
            out.push(bytes(&self.pending));
            self.pending = rest;
        }
        out
    }

    /// What is left when the user lets go (shorter than a chunk).
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        let out = bytes(&self.pending);
        self.pending.clear();
        Some(out)
    }
}

fn bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// The meter level, 0 to 1, from the buffer's RMS: -50 dBFS and below is
/// 0, full scale is 1.
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| if s.is_finite() { s * s } else { 0.0 }).sum();
    let rms = (sum / samples.len() as f32).sqrt();
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 50.0) / 50.0).clamp(0.0, 1.0)
}

/// One utterance: resample, chunk, meter.
#[derive(Debug, Clone)]
pub struct Talk {
    resampler: Resampler,
    chunker: Chunker,
    scratch: Vec<i16>,
    pub level: f32,
}

impl Talk {
    pub fn new(input_rate: f64) -> Talk {
        Talk {
            resampler: Resampler::new(input_rate),
            chunker: Chunker::default(),
            scratch: Vec::new(),
            level: 0.0,
        }
    }

    /// One microphone buffer (first channel). Returns the whole chunks ready.
    pub fn feed(&mut self, samples: &[f32]) -> Vec<Vec<u8>> {
        self.level = level(samples);
        self.scratch.clear();
        self.resampler.process(samples, &mut self.scratch);
        self.chunker.push(&self.scratch)
    }

    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.level = 0.0;
        self.chunker.flush()
    }
}

/// The overlay's meter: five bars.
pub fn meter(level: f32) -> String {
    let on = (level.clamp(0.0, 1.0) * 5.0).round() as usize;
    "▮".repeat(on) + &"▯".repeat(5 - on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_24_khz_samples_pass_through_in_40_ms_chunks() {
        let mut t = Talk::new(24_000.0);
        let input: Vec<f32> = (0..2000).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
        let chunks = t.feed(&input);
        assert_eq!(chunks.len(), 2, "1999 samples out, two whole chunks");
        assert_eq!(chunks[0].len(), CHUNK_SAMPLES * 2);
        assert_eq!(
            &chunks[0][..4],
            &[0x00, 0x40, 0x00, 0xc0],
            "16384, -16384 little endian"
        );
        let rest = t.finish().unwrap();
        assert_eq!(rest.len() / 2 + 2 * CHUNK_SAMPLES, 1999);
        assert_eq!(t.finish(), None);
    }

    #[test]
    fn resampling_keeps_the_duration_however_the_stream_is_cut() {
        // One second at 48 kHz is one second at 24 kHz.
        let input: Vec<f32> = (0..48_000).map(|i| ((i as f32) * 0.01).sin() * 0.3).collect();
        let mut whole = Vec::new();
        Resampler::new(48_000.0).process(&input, &mut whole);
        let mut cut = Vec::new();
        let mut r = Resampler::new(48_000.0);
        for part in input.chunks(441) {
            r.process(part, &mut cut);
        }
        assert_eq!(whole, cut);
        assert!((23_990..=24_000).contains(&whole.len()), "{}", whole.len());
        // 44.1 kHz too.
        let mut out = Vec::new();
        Resampler::new(44_100.0).process(&vec![0.0; 44_100], &mut out);
        assert!((23_990..=24_000).contains(&out.len()), "{}", out.len());
        // A nonsense rate falls back to pass-through.
        let mut out = Vec::new();
        Resampler::new(0.0).process(&[0.1; 10], &mut out);
        assert_eq!(out.len(), 9);
    }

    #[test]
    fn samples_are_clamped_and_the_meter_reads_dbfs() {
        assert_eq!(to_i16(2.0), 32767);
        assert_eq!(to_i16(-2.0), -32767);
        assert_eq!(to_i16(f32::NAN), 0);
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0.0; 100]), 0.0);
        assert!((level(&[1.0; 100]) - 1.0).abs() < 1e-6);
        let quiet = level(&[0.001; 100]); // -60 dBFS
        assert_eq!(quiet, 0.0);
        let mid = level(&[0.0316; 100]); // about -30 dBFS
        assert!((mid - 0.4).abs() < 0.01, "{mid}");
        assert_eq!(meter(0.0), "▯▯▯▯▯");
        assert_eq!(meter(0.4), "▮▮▯▯▯");
        assert_eq!(meter(1.5), "▮▮▮▮▮");
    }
}
