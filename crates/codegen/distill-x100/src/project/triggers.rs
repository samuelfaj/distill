// Modified for Distill by Samuel Fajreldines, 2026.
//! The number phrases in a message that change a run (upstream `lib/triggers.mjs`).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;

const COUNT: &str = r"(?:[0-9]+|one|two|three|four|five|six|seven|eight|nine|ten)";

struct Phrase {
    word: &'static str,
    turns: &'static str,
    pattern: String,
}

fn phrases() -> &'static [Phrase] {
    static PHRASES: OnceLock<Vec<Phrase>> = OnceLock::new();
    PHRASES.get_or_init(|| {
        vec![
            Phrase {
                word: "versions",
                turns: "several versions of the idea",
                pattern: format!(r"\b{COUNT} versions?\b"),
            },
            Phrase {
                word: "a length of work",
                turns: "a clock that uses all the time",
                pattern: format!(
                    r"\bfor {COUNT} (?:hours?|days?)\b|\buntil [0-9]{{1,2}}(?::[0-9]{{2}})? ?(?:am|pm)\b|\buse all (?:the )?(?:night|day)\b"
                ),
            },
            Phrase {
                word: "rounds of judging",
                turns: "a number of judge rounds",
                pattern: format!(r"\b{COUNT} rounds? of judging\b"),
            },
            Phrase {
                word: "verification",
                turns: "no property checks",
                pattern: r"\bno verification\b".to_owned(),
            },
            Phrase {
                word: "subagents",
                turns: "a cap on helpers",
                pattern: format!(r"\bmax(?:imum)? {COUNT} subagents?\b"),
            },
        ]
    })
}

fn matcher(index: usize) -> &'static Regex {
    static MATCHERS: OnceLock<Vec<Regex>> = OnceLock::new();
    &MATCHERS.get_or_init(|| {
        phrases()
            .iter()
            .map(|phrase| Regex::new(&format!("(?i){}", phrase.pattern)).expect("valid trigger"))
            .collect()
    })[index]
}

/// One phrase that would turn on a mode after the skill name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub word: &'static str,
    pub found: String,
    pub turns: &'static str,
    pub line: usize,
}

/// Each hit says the line of its first appearance, so the owner can find it.
pub fn trigger_hits(text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, phrase) in phrases().iter().enumerate() {
        for found in matcher(index).find_iter(text) {
            let key = format!("{}|{}", phrase.word, found.as_str().to_lowercase());
            if seen.insert(key) {
                hits.push(Hit {
                    word: phrase.word,
                    found: found.as_str().to_owned(),
                    turns: phrase.turns,
                    line: text[..found.start()].split('\n').count(),
                });
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_number_phrase_in_the_router_is_known_and_a_mode_word_is_not() {
        let phrases = [
            "3 versions",
            "for 10 hours",
            "for 2 days",
            "until 6am",
            "5 rounds of judging",
            "max 5 subagents",
        ];
        for phrase in phrases {
            assert!(!trigger_hits(phrase).is_empty(), "{phrase}");
        }
        let words = "a status page for my shop, an overnight oats app, a mockup tool, wrap up the resume builder, report cards, explain this page, morning habits, continue reading, judge a contest, setup guide, an adhd planner, a quick fast rapid prototype mvp";
        assert_eq!(
            trigger_hits(words),
            [],
            "a word that names a mode is a plain word"
        );
        assert_eq!(
            trigger_hits("Keep it small, no verification please.")[0].word,
            "verification"
        );
    }

    #[test]
    fn a_hit_says_its_word_what_it_turns_on_and_the_line_it_is_on() {
        let hits = trigger_hits("Morning habits, and a long line.\nKeep it up for 2 days.");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].word, "a length of work");
        assert_eq!(hits[0].found, "for 2 days");
        assert_eq!(hits[0].turns, "a clock that uses all the time");
        assert_eq!(hits[0].line, 2);
        let cases = [
            ("3 versions", "versions", "several versions of the idea"),
            (
                "for 10 hours",
                "a length of work",
                "a clock that uses all the time",
            ),
            (
                "until 6am",
                "a length of work",
                "a clock that uses all the time",
            ),
            (
                "3 rounds of judging",
                "rounds of judging",
                "a number of judge rounds",
            ),
            ("max 2 subagents", "subagents", "a cap on helpers"),
        ];
        for (text, word, turns) in cases {
            let hits = trigger_hits(&format!("please, {text}"));
            assert_eq!(hits.len(), 1, "{text}");
            assert_eq!(hits[0].word, word, "{text}");
            assert_eq!(hits[0].turns, turns, "{text}");
        }
    }

    #[test]
    fn the_same_words_on_one_line_are_reported_once() {
        let hits = trigger_hits("3 versions and 3 versions");
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn digits_in_a_number_phrase_are_ascii_only() {
        assert!(trigger_hits("until ٦am").is_empty());
        assert!(trigger_hits("٦ versions").is_empty());
    }
}
