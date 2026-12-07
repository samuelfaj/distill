// Modified for Distill by Samuel Fajreldines, 2026.
//! Small text helpers shared by the reports, the status and the gallery
//! (upstream `lib/text.mjs`).

use std::collections::BTreeSet;

use chrono::{DateTime, Local};

/// `1 run`, `2 runs`.
pub fn plural(count: usize, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}

/// How a stored verdict reads in a sentence.
pub fn verdict_say(verdict: &str) -> String {
    match verdict {
        "ship" => "ready to ship".to_owned(),
        "dud" => "needs work".to_owned(),
        other => other.to_owned(),
    }
}

/// A date the way a person says it, `Nov 19, 4:56 AM`, in local time. Empty when it does not parse.
pub fn when(iso: &str) -> String {
    DateTime::parse_from_rfc3339(iso)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%b %-d, %-I:%M %p")
                .to_string()
        })
        .unwrap_or_default()
}

/// Whitespace runs as one space, trimmed.
pub fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

const TITLES: [&str; 5] = ["Mr", "Mrs", "Ms", "Dr", "St"];

/// Whether `line[..=index]`, ending in `.`, `!` or `?`, ends a sentence: the
/// next character is a space followed by a capital, a backtick, a quote or an
/// opening bracket, or the end; a full stop after a title or a lone capital
/// initial does not end one.
fn ends_sentence(line: &str, index: usize) -> bool {
    let rest = &line[index + 1..];
    let next_ok = rest.is_empty() || {
        let trimmed = rest.trim_start();
        trimmed.len() < rest.len()
            && trimmed.chars().next().is_some_and(|c| {
                c.is_ascii_uppercase() || matches!(c, '`' | '"' | '\'' | '(' | '[')
            })
    };
    if !next_ok {
        return false;
    }
    let before = &line[..index];
    let word_start = before
        .char_indices()
        .rev()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let word = &before[word_start..];
    !(TITLES.contains(&word) || (word.len() == 1 && word.chars().all(|c| c.is_ascii_uppercase())))
}

fn next_sentence_end(line: &str, from: usize) -> Option<usize> {
    let mut index = from;
    while let Some(offset) = line[index..].find(['.', '!', '?']) {
        let at = index + offset;
        // A sentence needs at least one character before its mark.
        if at > from && ends_sentence(line, at) {
            return Some(at + 1);
        }
        index = at + 1;
    }
    None
}

/// The sentence that says what a run is. A sentence under 20 characters is a
/// lead-in, so the next one goes with it.
pub fn first_sentence(text: &str) -> String {
    const LEAD_IN: usize = 20;
    let line = flat(text);
    let mut end = 0;
    loop {
        let start = end + (line[end..].len() - line[end..].trim_start().len());
        let Some(next) = next_sentence_end(&line, start) else {
            return line;
        };
        end = next;
        // Upstream counts UTF-16 units, not bytes.
        if line[..end].encode_utf16().count() >= LEAD_IN || end >= line.len() {
            return line[..end].to_owned();
        }
    }
}

pub fn after_first_sentence(text: &str) -> String {
    let line = flat(text);
    let first = first_sentence(text);
    line[first.len().min(line.len())..].trim().to_owned()
}

/// A line cut at a word, with an ellipsis, when it is longer than `max` characters.
pub fn clip_words(text: &str, max: usize) -> String {
    let line = flat(text);
    if line.chars().count() <= max {
        return line;
    }
    let cut: String = line.chars().take(max).collect();
    let cut = match cut.rfind(char::is_whitespace) {
        Some(at) if !cut.ends_with(char::is_whitespace) => cut[..at].to_owned(),
        _ => cut,
    };
    let cut =
        cut.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '.'));
    format!("{cut}…")
}

// Upstream builds its filler set with `split()` and no separator, so it holds
// one long string and filters nothing. Its 0.33 threshold was measured that
// way, so no word is filtered here either.
fn content_words(text: &str) -> BTreeSet<String> {
    let lower = text.to_lowercase();
    let mut words = BTreeSet::new();
    let mut current = String::new();
    let mut flush = |current: &mut String| {
        if current.len() >= 3 {
            let word = if current.len() > 4 && current.ends_with('s') {
                current[..current.len() - 1].to_owned()
            } else {
                current.clone()
            };
            words.insert(word);
        }
        current.clear();
    };
    for c in lower.chars() {
        if c.is_ascii_lowercase() {
            current.push(c);
        } else {
            flush(&mut current);
        }
    }
    flush(&mut current);
    words
}

/// Two sentences say the same thing when a third of the shorter one's words are in the other.
pub fn same_ground(a: &str, b: &str) -> bool {
    let first = content_words(a);
    let second = content_words(b);
    let shared = first.intersection(&second).count();
    let smaller = first.len().min(second.len());
    shared >= 3 && smaller > 0 && shared as f64 / smaller as f64 >= 0.33
}

/// What a card says a run is: the first sentence of its pitch, cut at 240 characters.
pub fn say_what(pitch: &str) -> String {
    clip_words(&first_sentence(pitch), 240)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sentence_keeps_titles_and_lead_ins() {
        assert_eq!(
            first_sentence("A kana flashcard trainer. It drills you."),
            "A kana flashcard trainer."
        );
        assert_eq!(
            first_sentence("Hey! A kana trainer for the phone. More."),
            "Hey! A kana trainer for the phone."
        );
        assert_eq!(
            first_sentence("Built by Dr. Smith for kids. Fun."),
            "Built by Dr. Smith for kids."
        );
        assert_eq!(first_sentence("no stop at all"), "no stop at all");
        assert_eq!(
            after_first_sentence("A kana flashcard trainer. It drills you."),
            "It drills you."
        );
    }

    #[test]
    fn an_initial_before_a_bang_does_not_end_the_sentence() {
        assert_eq!(
            first_sentence("This app gives you a real Plan B! It works well."),
            "This app gives you a real Plan B! It works well."
        );
    }

    #[test]
    fn a_lead_in_is_measured_in_characters_not_bytes() {
        assert_eq!(
            first_sentence("Café déjà vu été. Next one."),
            "Café déjà vu été. Next one."
        );
    }

    #[test]
    fn clip_and_plural() {
        assert_eq!(clip_words("one two three four", 9), "one two…");
        assert_eq!(clip_words("short", 9), "short");
        assert_eq!(plural(1, "run"), "1 run");
        assert_eq!(plural(2, "run"), "2 runs");
        assert_eq!(verdict_say("dud"), "needs work");
    }

    #[test]
    fn same_ground_needs_three_shared_words() {
        assert!(same_ground(
            "tap the terrarium to bloom moss",
            "the terrarium blooms moss on tap"
        ));
        assert!(!same_ground("a budget tracker", "a racing game"));
    }
}
