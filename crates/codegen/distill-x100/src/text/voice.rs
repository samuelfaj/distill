// Modified for Distill by Samuel Fajreldines, 2026.
//! Voice marks and their warnings (upstream `lib/voice.mjs`).

use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Voice {
    pub contractions: usize,
    pub first_person: usize,
    pub questions: usize,
}

fn regex(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| {
        RegexBuilder::new(source)
            .case_insensitive(true)
            .build()
            .unwrap()
    })
}

fn regex_exact(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).unwrap())
}

pub(crate) fn voice_of(text: &str) -> Voice {
    static CONTRACTION: OnceLock<Regex> = OnceLock::new();
    static FIRST: OnceLock<Regex> = OnceLock::new();
    static S_CONTRACTION: OnceLock<Regex> = OnceLock::new();
    let contractions = regex(
        &CONTRACTION,
        r"\p{L}(?:n['’]t|['’](?:re|ve|ll|d|m))|['’](?:re|ve|ll|d|m)",
    )
    .find_iter(text)
    .filter(|m| {
        if matches!(m.as_str().chars().next(), Some('\'' | '’'))
            && !text[..m.start()]
                .chars()
                .last()
                .is_some_and(char::is_alphabetic)
        {
            return false;
        }
        text[m.end()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphabetic())
    })
    .count()
        + regex(
            &S_CONTRACTION,
            r"(?-u:\b)(?:it|that|there|here|what|who|let|he|she)['’]s(?-u:\b)",
        )
        .find_iter(text)
        .count();
    let first_person = regex_exact(
        &FIRST,
        r"(?-u:\b)(?:I|I['’](?:m|ve|ll|d)|[Mm]e|[Mm]y|[Mm]ine|[Mm]yself|[Ww]e|[Ww]e['’](?:re|ve|ll|d)|[Oo]ur|[Oo]urs|[Oo]urselves|[Uu]s)(?-u:\b)",
    )
    .find_iter(text)
    .count();
    let questions = text
        .match_indices('?')
        .filter(|(at, _)| {
            let after = &text[at + 1..];
            match after.chars().next() {
                None => true,
                Some(c) => {
                    c.is_whitespace() || matches!(c, '"' | '\'' | '”' | '’' | ')' | ']' | '*')
                }
            }
        })
        .count();
    Voice {
        contractions,
        first_person,
        questions,
    }
}

pub(crate) fn add_voice(total: &mut Voice, text: &str) {
    let voice = voice_of(text);
    total.contractions += voice.contractions;
    total.first_person += voice.first_person;
    total.questions += voice.questions;
}

pub(crate) const CONTRACTION_PROFILES: &[&str] =
    &["ui", "message", "marketing", "article", "narrative"];
pub(crate) const FIRST_PERSON_PROFILES: &[&str] = &["message", "article", "narrative"];

const MIN_MARKS: [(&str, usize); 3] = [("contractions", 3), ("first_person", 3), ("questions", 2)];
const MIN_MARKS_ALL_GONE: [(&str, usize); 3] =
    [("contractions", 2), ("first_person", 2), ("questions", 1)];
const KEPT_SHARE: f64 = 0.5;

fn value(voice: &Voice, key: &str) -> usize {
    match key {
        "contractions" => voice.contractions,
        "first_person" => voice.first_person,
        _ => voice.questions,
    }
}

fn lost(before: &Voice, after: &Voice, key: &str) -> bool {
    if key == "questions" && value(before, key) >= 1 && value(after, key) == 0 {
        return true;
    }
    let minimum = MIN_MARKS
        .iter()
        .find(|(name, _)| *name == key)
        .map_or(0, |(_, value)| *value);
    value(before, key) >= minimum
        && (value(after, key) as f64) < value(before, key) as f64 * KEPT_SHARE
}

struct Mark {
    key: &'static str,
    code: &'static str,
    label: &'static str,
    advice: &'static str,
}

fn protected_marks(profile: &str, level: &str) -> Vec<Mark> {
    let mut marks = Vec::new();
    if CONTRACTION_PROFILES.contains(&profile) && level != "strict" {
        marks.push(Mark {
            key: "contractions",
            code: "voice-contractions",
            label: "contractions",
            advice: "If the author writes this way, keep it",
        });
    }
    if FIRST_PERSON_PROFILES.contains(&profile) {
        marks.push(Mark {
            key: "first_person",
            code: "voice-first-person",
            label: "\"I\" and \"we\" words",
            advice: "A person is speaking here, so keep the person",
        });
    }
    marks.push(Mark {
        key: "questions",
        code: "voice-questions",
        label: "questions",
        advice: "Check that no question was turned into a statement",
    });
    marks
}

pub(crate) trait Collector {
    fn warn(&mut self, code: &str, message: String);
    fn error(&mut self, code: &str, message: String);
}

pub(crate) fn compare_voice(
    before: &Voice,
    after: &Voice,
    profile: &str,
    level: &str,
    collector: &mut dyn Collector,
) -> Vec<&'static str> {
    let mut warned = Vec::new();
    for mark in protected_marks(profile, level) {
        if !lost(before, after, mark.key) {
            continue;
        }
        let hint = if mark.key == "contractions" {
            " (\"100x text voice <before> <after>\" counts the whole text)"
        } else {
            ""
        };
        collector.warn(
            mark.code,
            format!(
                "{} went from {} to {} in the sentences that were kept{}. {}",
                mark.label,
                value(before, mark.key),
                value(after, mark.key),
                hint,
                mark.advice
            ),
        );
        warned.push(mark.code);
    }
    warned
}

pub(crate) struct CutVoice {
    pub whole: Voice,
    pub left: Voice,
    pub cut: Voice,
}

pub(crate) fn compare_cut_voice(
    voices: &CutVoice,
    profile: &str,
    level: &str,
    collector: &mut dyn Collector,
    already: &[&'static str],
) {
    for mark in protected_marks(profile, level) {
        let minimum = MIN_MARKS
            .iter()
            .find(|(name, _)| *name == mark.key)
            .map_or(0, |(_, value)| *value);
        let minimum_gone = MIN_MARKS_ALL_GONE
            .iter()
            .find(|(name, _)| *name == mark.key)
            .map_or(0, |(_, value)| *value);
        let gone =
            value(&voices.left, mark.key) == 0 && value(&voices.cut, mark.key) >= minimum_gone;
        if already.contains(&mark.code)
            || (!gone
                && (value(&voices.cut, mark.key) < minimum
                    || (value(&voices.left, mark.key) as f64)
                        >= value(&voices.whole, mark.key) as f64 * KEPT_SHARE))
        {
            continue;
        }
        collector.warn(
            mark.code,
            format!(
                "{} went from {} to {} in the whole text, because the sentences that carried them were cut. {}",
                mark.label,
                value(&voices.whole, mark.key),
                value(&voices.left, mark.key),
                mark.advice
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contraction_after_another_contraction_is_counted() {
        assert_eq!(voice_of("Shouldn't've it.").contractions, 2);
    }

    #[test]
    fn first_person_is_case_sensitive() {
        assert_eq!(voice_of("I wrote this.").first_person, 1);
        assert_eq!(voice_of("We wrote this.").first_person, 1);
        assert_eq!(
            voice_of("It costs $5, i.e. cheap. US and ME.").first_person,
            0
        );
    }

    #[test]
    fn counting_many_contractions_reuses_the_regex() {
        let start = std::time::Instant::now();
        let mut total = Voice::default();
        for _ in 0..5000 {
            add_voice(&mut total, "It's fine, we don't know.");
        }
        assert_eq!(total.contractions, 10000);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "took {:?}",
            start.elapsed()
        );
    }
}
