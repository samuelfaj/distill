// Modified for Distill by Samuel Fajreldines, 2026.
//! Tokens, sentence splitting and reading measures (upstream `lib/text.mjs`).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

const UNIT_WORDS: &[&str] = &[
    "ms", "s", "sec", "secs", "min", "mins", "h", "hr", "hrs", "kb", "mb", "gb", "tb", "px", "pt",
    "kg", "mg", "lb", "lbs", "cm", "mm", "km", "mi", "ft", "fps", "hz", "khz", "mhz", "ghz", "xp",
    "hp", "mp", "dpi", "rpm", "bpm", "mph", "kph", "kbps", "mbps", "gbps",
];

const ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "vs", "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "no", "fig", "approx",
    "inc", "ltd", "co", "cf", "al", "ca", "vol", "pp", "ed", "est", "resp", "dept", "etc",
];

const NUMBERED: &[&str] = &[
    "rev", "ver", "eq", "ref", "ch", "sec", "ext", "tel", "art", "sect", "para", "pt", "nr",
];

fn word_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\p{L}[\p{L}\p{M}\p{N}'’_-]*|\p{N}[\p{N}.,:/+%-]*").unwrap())
}

pub fn tokenize(text: &str) -> Vec<String> {
    word_regex()
        .find_iter(text)
        .map(|m| m.as_str().to_owned())
        .collect()
}

pub fn count_words(text: &str) -> usize {
    let units: HashSet<&str> = UNIT_WORDS.iter().copied().collect();
    let tokens = tokenize(text);
    let mut count = 0;
    let mut index = 0;
    while index < tokens.len() {
        count += 1;
        if tokens[index].chars().next().is_some_and(|c| c.is_numeric())
            && let Some(next) = tokens.get(index + 1)
            && units.contains(next.to_lowercase().as_str())
        {
            index += 1;
        }
        index += 1;
    }
    count
}

/// True when the text is mostly Latin letters, so English word rules can read it.
pub fn is_latin_script(text: &str) -> bool {
    let mut letters = 0usize;
    let mut latin = 0usize;
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        if c.is_ascii_alphabetic() || is_latin_char(c) {
            latin += 1;
        }
    }
    if letters == 0 {
        return true;
    }
    latin as f64 / letters as f64 >= 0.5
}

fn is_latin_char(c: char) -> bool {
    // Latin-1 letters and Latin Extended, enough for accented European text.
    let code = c as u32;
    (0x00C0..=0x024F).contains(&code) || (0x1E00..=0x1EFF).contains(&code)
}

fn boundary_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"([.!?…]+)(["'”’)\]]*)(\s+)"#).unwrap())
}

pub fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut start = 0usize;
    for caps in boundary_regex().captures_iter(text) {
        let whole = caps.get(0).unwrap();
        let punctuation = caps.get(1).unwrap().as_str();
        let before = &text[start..whole.start()];
        let after = &text[whole.end()..];
        if !is_boundary(before, punctuation, after) {
            continue;
        }
        let end = whole.start()
            + caps.get(1).unwrap().as_str().len()
            + caps.get(2).unwrap().as_str().len();
        push_sentence(&mut sentences, &text[start..end]);
        start = whole.end();
    }
    push_sentence(&mut sentences, &text[start..]);
    sentences
}

fn push_sentence(list: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        list.push(trimmed.to_owned());
    }
}

fn is_boundary(before: &str, punctuation: &str, after: &str) -> bool {
    let trimmed = after.trim_start();
    let Some(next) = trimmed.chars().next() else {
        return true;
    };
    let opens = next.is_uppercase()
        || next.is_numeric()
        || matches!(next, '"' | '\'' | '“' | '‘' | '(' | '[' | '¿' | '¡');
    if !opens {
        return false;
    }
    if punctuation != "." {
        return true;
    }
    let tail: String = before
        .chars()
        .rev()
        .take(16)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let last_word = trailing_word(&tail);
    let last_word = if has_apostrophe_word(&last_word) {
        String::new()
    } else {
        last_word.replace(['\'', '’'], "")
    };
    if last_word.chars().count() == 1 && last_word.chars().all(char::is_alphabetic) {
        return false;
    }
    if ABBREVIATIONS.contains(&last_word.as_str()) {
        return last_word == "etc" && next.is_uppercase();
    }
    if NUMBERED.contains(&last_word.as_str()) && next.is_numeric() {
        return false;
    }
    true
}

fn trailing_word(tail: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"([\p{L}.'’]+)$").unwrap());
    re.captures(tail)
        .and_then(|caps| caps.get(1))
        .map_or(String::new(), |m| m.as_str().to_lowercase())
}

fn has_apostrophe_word(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\p{L}['’]\p{L}").unwrap());
    re.is_match(text)
}

pub fn count_syllables(word: &str) -> usize {
    let mut w: String = word
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase())
        .collect();
    if w.is_empty() {
        return 0;
    }
    if w.len() <= 3 {
        return 1;
    }
    static END: OnceLock<Regex> = OnceLock::new();
    static START_Y: OnceLock<Regex> = OnceLock::new();
    let end = END.get_or_init(|| Regex::new(r"(?:[^laeiouy]es|ed|[^laeiouy]e)$").unwrap());
    let start_y = START_Y.get_or_init(|| Regex::new(r"^y").unwrap());
    w = end.replacen(&w, 1, "").into_owned();
    w = start_y.replacen(&w, 1, "").into_owned();
    static GROUPS: OnceLock<Regex> = OnceLock::new();
    let groups = GROUPS.get_or_init(|| Regex::new(r"[aeiouy]{1,2}").unwrap());
    let count = groups.find_iter(&w).count();
    if count == 0 { 1 } else { count }
}

pub fn readability(words: f64, sentences: f64, syllables: f64) -> (f64, f64) {
    if words == 0.0 || sentences == 0.0 {
        return (0.0, 0.0);
    }
    let words_per_sentence = words / sentences;
    let syllables_per_word = syllables / words;
    let grade = round(
        (0.39 * words_per_sentence + 11.8 * syllables_per_word - 15.59).max(0.0),
        1,
    );
    let ease = round(
        (206.835 - 1.015 * words_per_sentence - 84.6 * syllables_per_word).clamp(0.0, 100.0),
        1,
    );
    (grade, ease)
}

pub fn mean(values: &[usize]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<usize>() as f64 / values.len() as f64
}

pub fn stdev(values: &[usize]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let m = mean(values);
    let variance = values
        .iter()
        .map(|value| (*value as f64 - m).powi(2))
        .sum::<f64>()
        / values.len() as f64;
    variance.sqrt()
}

pub fn round(value: f64, places: i32) -> f64 {
    let factor = 10f64.powi(places);
    (value * factor).round() / factor
}

/// The way `String(length)` writes a number.
pub fn js_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e21 {
        return (value as i64).to_string();
    }
    format!("{value}")
}

/// `toFixed(1)` for the positive values the reports use.
pub fn to_fixed1(value: f64) -> String {
    format!("{value:.1}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_keeps_contractions_and_number_units() {
        assert_eq!(
            tokenize("Don't wait 3.5 ms for 12 files."),
            vec!["Don't", "wait", "3.5", "ms", "for", "12", "files"]
        );
        assert_eq!(count_words("Don't wait 3.5 ms for 12 files."), 6);
    }

    #[test]
    fn non_ascii_digits_count_as_numbers() {
        assert_eq!(count_words("٣ ms"), 1);
        assert_eq!(split_sentences("Done. ٣ things remain.").len(), 2);
        assert_eq!(split_sentences("See sec. ٣ for details.").len(), 1);
    }

    #[test]
    fn sentence_split_keeps_abbreviations() {
        assert_eq!(
            split_sentences("Use e.g. this. Then that."),
            vec!["Use e.g. this.", "Then that."]
        );
    }
}
