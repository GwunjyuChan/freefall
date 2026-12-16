//! The parts of Python's `unicodedata` and `str` the safety rules use.

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::unicode_tables::{CASEFOLD, LETTER_SCRIPTS, SCRIPTS};

/// `str.casefold()`: full case folding (Paßwort -> passwort).
pub fn casefold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match CASEFOLD.binary_search_by(|(k, _)| k.cmp(&c)) {
            Ok(i) => out.push_str(CASEFOLD[i].1),
            Err(_) => out.push(c),
        }
    }
    out
}

pub fn nfkc(s: &str) -> String {
    s.nfkc().collect()
}

pub fn nfd(s: &str) -> String {
    s.nfd().collect()
}

pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

fn category(c: &'static str) -> Regex {
    Regex::new(&format!(r"^\p{{{c}}}$")).unwrap()
}

static MN: LazyLock<Regex> = LazyLock::new(|| category("Mn"));
static CC: LazyLock<Regex> = LazyLock::new(|| category("Cc"));
static CF: LazyLock<Regex> = LazyLock::new(|| category("Cf"));
static ND: LazyLock<Regex> = LazyLock::new(|| category("Nd"));
static L: LazyLock<Regex> = LazyLock::new(|| category("L"));
static N: LazyLock<Regex> = LazyLock::new(|| category("N"));
static P: LazyLock<Regex> = LazyLock::new(|| category("P"));

fn is(re: &Regex, c: char) -> bool {
    re.is_match(c.encode_utf8(&mut [0; 4]))
}

/// `unicodedata.category(c) == "Mn"` (a nonspacing combining mark).
pub fn is_mn(c: char) -> bool {
    is(&MN, c)
}

/// Category Cc: a control character.
pub fn is_cc(c: char) -> bool {
    is(&CC, c)
}

/// Category Cf: a format character (zero-width, bidi).
pub fn is_cf(c: char) -> bool {
    is(&CF, c)
}

/// Category Nd: a decimal digit in any script.
pub fn is_nd(c: char) -> bool {
    is(&ND, c)
}

/// Category N (Nd, Nl, No): a number in any script.
pub fn is_number(c: char) -> bool {
    is(&N, c)
}

/// Category P: punctuation.
pub fn is_punct(c: char) -> bool {
    is(&P, c)
}

/// `str.isalpha()` for one character (categories Lu Ll Lt Lm Lo).
pub fn is_alpha(c: char) -> bool {
    is(&L, c)
}

/// The known script a letter's Unicode name starts with (LATIN, CJK ...),
/// or None.
pub fn letter_script(c: char) -> Option<&'static str> {
    let u = c as u32;
    let i = LETTER_SCRIPTS.partition_point(|(_, last, _)| *last < u);
    LETTER_SCRIPTS
        .get(i)
        .filter(|(first, _, _)| *first <= u)
        .map(|(_, _, s)| SCRIPTS[*s as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_python() {
        assert_eq!(casefold("Paßwort ΣΑΣ"), "passwort σασ");
        assert_eq!(nfkc("Ｓｅｎｄ 𝐒𝐞𝐧𝐝 ﬁ"), "Send Send fi");
        assert_eq!(letter_script('a'), Some("LATIN"));
        assert_eq!(letter_script('д'), Some("CYRILLIC"));
        assert_eq!(letter_script('中'), Some("CJK"));
        assert_eq!(letter_script('ー'), Some("KATAKANA"));
        assert_eq!(letter_script('α'), None);
        assert!(is_mn('\u{301}') && is_cc('\t') && is_cf('\u{200b}') && is_nd('١') && is_alpha('ª'));
    }
}
