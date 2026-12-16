//! What a push-to-talk recording asks for, before anything is planned
//! (`audio/utterance.py`).
//!
//! - [`heard_speech`]: false for silence. Nothing is transcribed (or sent to
//!   a cloud speech service) for a recording without one loud enough moment.
//! - [`clean_transcript`]: drops the non-speech tags speech-to-text writes
//!   for noise ("[BLANK_AUDIO]", "(coughing)", "[gunshot]", "♪").
//! - [`is_stop`]: the whole utterance is a stop word ("stop", "arrête",
//!   "توقف" ...). The session stops the running task instead of starting one.
//!
//! Stop words are whole utterances only, so "stop the timer" stays a task.

use std::collections::HashSet;
use std::sync::LazyLock;

use rustfall_brain::commands::text::{py_strip, squash};
use rustfall_brain::safety::unicode::{is_alpha, is_mn, is_number, is_punct, nfd};
use rustfall_llm::pyre::{NONE, PyRegex};

/// Quieter than this in every 30 ms window: digital or near silence. Far
/// below speech from any microphone (about -40 to -15 dBFS).
pub const SILENCE_DBFS: f64 = -55.0;
const WINDOW_S: f64 = 0.03;

/// Loudness of 16-bit mono PCM (`vad.rms_dbfs`).
pub fn rms_dbfs(pcm: &[u8]) -> f64 {
    let n = pcm.len() / 2;
    if n == 0 {
        return -120.0;
    }
    let acc: f64 = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| {
            let x = i64::from(i16::from_le_bytes(*b));
            (x * x) as f64
        })
        .sum::<f64>()
        / n as f64;
    if acc <= 0.0 {
        return -120.0;
    }
    20.0 * (acc.sqrt() / 32768.0).log10()
}

pub fn heard_speech(pcm: &[u8], rate: u32) -> bool {
    let step = 2.max((f64::from(rate) * WINDOW_S) as usize * 2);
    pcm.chunks(step).any(|w| rms_dbfs(w) > SILENCE_DBFS)
}

/// [BLANK_AUDIO], [ Silence ], (coughs), (music), *laughs*, ♪ ... ♪
static TAGS: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\[[^\]]*\]|\([^)]*\)|\*[^*]*\*|[♪♫]+").unwrap());

/// The spoken words only; "" when the transcript holds nothing but noise tags.
pub fn clean_transcript(text: &str) -> String {
    let words = TAGS.replace_all(text, " ");
    if !words.chars().any(|c| is_alpha(c) || is_number(c)) {
        return String::new();
    }
    squash(&words)
}

/// Lower case, no punctuation except ' and -, no combining marks (Arabic
/// short vowels, decomposed accents), single spaces.
fn norm(text: &str) -> String {
    let lower: String = text.replace('’', "'").chars().flat_map(char::to_lowercase).collect();
    let s: String = nfd(&lower)
        .chars()
        .filter(|&c| !is_mn(c))
        .map(|c| if is_punct(c) && c != '\'' && c != '-' { ' ' } else { c })
        .collect();
    squash(&s).trim_matches([' ', '\'', '-']).to_string()
}

const STOP_WORDS: &[&str] = &[
    // English
    "stop",
    "stop it",
    "stop now",
    "stop that",
    "stop stop",
    "cancel",
    "cancel that",
    "cancel it",
    "abort",
    "halt",
    "never mind",
    "nevermind",
    "freeze",
    // French
    "arrête",
    "arrete",
    "arrêtez",
    "arretez",
    "arrête-toi",
    "arrête toi",
    "arrête ça",
    "stoppe",
    "annule",
    "annuler",
    // Spanish, Portuguese
    "para",
    "pare",
    "detente",
    "alto",
    "cancela",
    "basta",
    "parar",
    // German
    "stopp",
    "abbrechen",
    "aufhören",
    "hör auf",
    // Arabic (with and without the article and hamza forms)
    "توقف",
    "وقف",
    "قف",
    "أوقف",
    "اوقف",
    "كفى",
    "إلغاء",
    "الغاء",
    "ألغ",
    "الغ",
    // Hindi, Chinese, Japanese, Korean, Russian
    "रुको",
    "बंद करो",
    "रुक जाओ",
    "停",
    "停止",
    "停下",
    "别动",
    "取消",
    "止めて",
    "やめて",
    "ストップ",
    "止まれ",
    "멈춰",
    "그만",
    "정지",
    "стоп",
    "остановись",
    "хватит",
    "отмена",
];

static STOPS: LazyLock<HashSet<String>> = LazyLock::new(|| STOP_WORDS.iter().map(|w| norm(w)).collect());
const POLITE: &str = r"hey|ok|okay|please|freefall|s'il te plait|por favor|bitte|من فضلك";
static LEAD: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(&format!(r"^(?:(?:{POLITE})\s+)+"), NONE));
static TRAIL: LazyLock<PyRegex> = LazyLock::new(|| PyRegex::new(&format!(r"(?:\s+(?:{POLITE}))+$"), NONE));

pub fn is_stop(text: &str) -> bool {
    let s = norm(&clean_transcript(text));
    let lead = LEAD.sub(&s, "").into_owned();
    let trimmed = TRAIL.sub(&lead, "").into_owned();
    let s = py_strip(&trimmed);
    if STOPS.contains(s) {
        return true;
    }
    // "stop, stop" / "arrête arrête"
    let joined = squash(s);
    let parts: Vec<&str> = joined.split(' ').filter(|p| !p.is_empty()).collect();
    matches!(parts.len(), 2 | 3) && parts.iter().all(|p| *p == parts[0]) && STOPS.contains(parts[0])
}
