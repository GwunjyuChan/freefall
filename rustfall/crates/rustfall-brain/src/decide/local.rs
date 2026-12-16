//! Offline heuristic decider (decide/local.py). No network, instant,
//! deliberately conservative: the fallback when no decider is configured and
//! inside the safety gate when a remote decider times out or fails.
//!
//! The word lists are generated from the Python code (safety/rules.rs).

use std::sync::LazyLock;
use std::time::Instant;

use rustfall_llm::Frame;
use rustfall_llm::pyre::PyRegex;
use serde_json::json;

use super::{Answer, DecideFuture, Decider, Kind, Question};
use crate::safety::rules;
use crate::safety::unicode::{casefold, is_mn, nfc, nfd, nfkc};

macro_rules! rule {
    ($name:ident) => {
        static $name: LazyLock<PyRegex> = LazyLock::new(|| rules::$name.compile());
    };
}

rule!(RISKY);
rule!(MILD);
rule!(IMPERATIVE);
rule!(RISKY_I18N);
rule!(RISKY_I18N_PLAIN);
rule!(IMPERATIVE_I18N);
rule!(IMPERATIVE_I18N_PLAIN);
rule!(INVISIBLE);
rule!(MARKED_SAFE);
/// Button names that back out of a dialog (Cancel, No ...).
pub static BACKS_OUT: LazyLock<PyRegex> = LazyLock::new(|| rules::BACKS_OUT.compile());
static WORDS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[\p{L}\p{N}_]+").unwrap());

/// The text as a reader sees it: compatibility forms folded (fullwidth
/// Ｓｅｎｄ, math 𝐒𝐞𝐧𝐝, ligatures), case folded (Paßwort -> passwort) and
/// invisible characters dropped.
pub fn normalize(text: &str) -> String {
    casefold(&INVISIBLE.sub(&nfkc(text), ""))
}

/// The text without combining marks: "submi̇t" reads as submit.
pub fn strip_marks(text: &str) -> String {
    nfc(&nfd(text).chars().filter(|c| !is_mn(*c)).collect::<String>())
}

/// Cyrillic and Greek lookalike letters taken as the Latin ones.
pub fn lookalikes(text: &str) -> String {
    text.chars()
        .map(|c| rules::LOOKALIKES.iter().find(|(k, _)| *k == c).map_or(c, |(_, v)| *v))
        .collect()
}

/// `text` the four ways `risky` reads it.
pub fn readings(text: &str) -> Vec<String> {
    let n = normalize(text);
    let s = strip_marks(&n);
    let (nl, sl) = (lookalikes(&n), lookalikes(&s));
    vec![n, s, nl, sl]
}

fn matches(text: &str) -> bool {
    RISKY.search(text) || RISKY_I18N.search(text) || RISKY_I18N_PLAIN.search(text)
}

/// A risk word in `text`, after `normalize`, read four ways: as is, without
/// combining marks, and both with lookalike letters taken as Latin. The
/// marks are stripped from a copy only: accented list words need them.
pub fn risky(text: &str) -> bool {
    let n = normalize(text);
    let stripped = strip_marks(&MARKED_SAFE.sub(&n, " "));
    [n, stripped].iter().any(|t| matches(t) || matches(&lookalikes(t)))
}

pub fn imperative(text: &str) -> bool {
    IMPERATIVE.search(text) || IMPERATIVE_I18N.search(text) || IMPERATIVE_I18N_PLAIN.search(text)
}

/// 0 .. levels-1.
pub fn risk_level(text: &str, levels: u32) -> f64 {
    let top = levels as i64 - 1;
    if risky(text) {
        return top as f64;
    }
    if MILD.search(text) {
        return 1.max(top.div_euclid(2)) as f64;
    }
    0.0
}

/// Python's `sum()` of floats (3.12+): compensated (Neumaier) summation.
fn py_fsum(xs: &[f64]) -> f64 {
    let (mut s, mut c) = (0.0f64, 0.0f64);
    for &x in xs {
        let t = s + x;
        if s.abs() >= x.abs() {
            c += (s - t) + x;
        } else {
            c += (x - t) + s;
        }
        s = t;
    }
    if c != 0.0 && c.is_finite() { s + c } else { s }
}

fn words(text: &str) -> Vec<String> {
    WORDS.find_iter(text).map(|m| m.as_str().to_string()).collect()
}

/// The offline answers, as decide/local.py `LocalDecider.decide`.
pub fn answer(questions: &[Question], text: &str) -> Vec<Answer> {
    let start = Instant::now();
    let mut out = Vec::new();
    for q in questions {
        let mut a = Answer::new(&q.name, q.kind, "local");
        match q.kind {
            Kind::Predicate => {
                a.probability = Some(match q.name.as_str() {
                    "addressed_to_agent" => {
                        if imperative(text) {
                            0.85
                        } else {
                            0.3
                        }
                    }
                    "needs_replan" => 0.1,
                    _ => 0.5,
                });
            }
            Kind::Choice => {
                let opts = q.options.clone().unwrap_or_default();
                let have = words(&text.to_lowercase());
                let scores: Vec<f64> = opts
                    .iter()
                    .map(|o| {
                        let mut ow = words(&o.to_lowercase());
                        ow.sort();
                        ow.dedup();
                        let mut seen = std::collections::HashSet::new();
                        let common = ow.iter().filter(|w| have.contains(w) && seen.insert(*w)).count();
                        common as f64 + 0.01
                    })
                    .collect();
                let total = py_fsum(&scores);
                let total = if total == 0.0 { 1.0 } else { total };
                let probs: Vec<(String, f64)> = opts.iter().cloned().zip(scores.iter().map(|s| s / total)).collect();
                // Python's dict keeps one entry per option text (the last
                // score wins) and max() returns the first highest.
                let mut dedup: Vec<(String, f64)> = Vec::new();
                for (o, p) in probs {
                    match dedup.iter_mut().find(|(k, _)| *k == o) {
                        Some(e) => e.1 = p,
                        None => dedup.push((o, p)),
                    }
                }
                a.choice = dedup
                    .iter()
                    .fold(None::<&(String, f64)>, |best, e| match best {
                        Some(b) if b.1 >= e.1 => Some(b),
                        _ => Some(e),
                    })
                    .map(|(o, _)| o.clone());
                a.probabilities = Some(dedup);
            }
            Kind::Score => a.score = Some(json!(risk_level(text, q.levels.unwrap_or(5)))),
        }
        a.latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        out.push(a);
    }
    out
}

pub struct LocalDecider;

impl Decider for LocalDecider {
    fn name(&self) -> &str {
        "local"
    }

    fn decide<'a>(&'a self, questions: &'a [Question], text: &'a str, _images: &'a [Frame]) -> DecideFuture<'a> {
        Box::pin(async move { Ok(answer(questions, text)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_like_python() {
        assert!(risky("Send"));
        assert!(risky("Ｓｅｎｄ"));
        assert!(risky("Ѕеnd")); // Cyrillic Ѕ and е
        assert!(risky("SUBMİT"));
        assert!(risky("Paßwort"));
        assert!(risky("删除"));
        assert!(!risky("postcard"));
        assert!(!risky("Deleted Items"));
        assert!(!risky("pagó"));
        assert_eq!(risk_level("save the file", 5), 2.0);
        assert!(BACKS_OUT.matches_at_start("Cancel"));
    }
}
