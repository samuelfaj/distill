// Modified for Distill by Samuel Fajreldines, 2026.
//! Who worked on a run, in the owner's words (upstream `lib/lineup.mjs`).

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

pub const LINEUP_MAX: usize = 100;

/// Characters a line never shows: controls, line breaks, zero-width marks, bidi marks and the BOM.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

fn light_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:green|yellow|amber|red)[\s\p{Pd}]+light\b")
            .expect("valid light regex")
    })
}

fn whole_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^\s*100x(?:-[a-z]+)?\s*:").expect("valid line regex"))
}

/// Text on one line with nothing in it that a reader cannot see.
pub fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() || is_hidden(c) {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out.trim().to_owned()
}

/// The text cut to at most `max` characters, ending in an ellipsis when it was cut.
pub fn cut_at(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    let mut cut: String = chars[..max.saturating_sub(1)].iter().collect();
    let end = cut.trim_end().len();
    cut.truncate(end);
    cut.push('…');
    cut
}

/// A model name as the line shows it: on one line, or `unnamed model` when it holds a light word.
pub fn model_name(text: &str) -> String {
    let name = one_line(text);
    if light_re().is_match(&name) {
        "unnamed model".to_owned()
    } else {
        name
    }
}

fn how() -> &'static str {
    "It is who worked and the rough split, in your own words and only as far as you know it, for example \"<model> builds, <model> judges\" with the real names."
}

/// What is wrong with a lineup, in words that say how to write it, or `None` when it is fine.
pub fn lineup_problem(value: &Value) -> Option<String> {
    let Some(text) = value.as_str() else {
        return Some(format!("lineup is empty. {}", how()));
    };
    if text.trim().is_empty() {
        return Some(format!("lineup is empty. {}", how()));
    }
    if text.chars().any(is_hidden) {
        return Some(format!(
            "lineup is one line, with no line break, control code or hidden character. {}",
            how()
        ));
    }
    let size = text.trim().chars().count();
    if size > LINEUP_MAX {
        return Some(format!(
            "lineup is {size} characters, and {LINEUP_MAX} is the most. {}",
            how()
        ));
    }
    if light_re().is_match(text) {
        return Some(format!(
            "lineup is who worked, and 100x adds the light itself from the run, so leave out \"green light\", \"yellow light\" and \"red light\". {}",
            how()
        ));
    }
    if whole_line_re().is_match(text) {
        return Some(format!(
            "lineup is only the middle of the line, and 100x adds the mode and the light. {}",
            how()
        ));
    }
    None
}

/// The lineup as the closing line shows it, or `None` when there is none to show.
pub fn shown_lineup(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let line = one_line(text);
    if line.is_empty() || light_re().is_match(&line) || whole_line_re().is_match(&line) {
        return None;
    }
    Some(cut_at(&line, LINEUP_MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_lineup_is_one_line_and_keeps_its_text() {
        assert_eq!(one_line("a\n\tb \u{7} c"), "a b c");
        assert_eq!(one_line("zero\u{200b}width\u{feff}"), "zero width");
        assert_eq!(
            lineup_problem(&json!("80% Sonnet-med, 20% Sonnet-max")),
            None
        );
        assert_eq!(lineup_problem(&json!("one model, two efforts")), None);
    }

    #[test]
    fn a_lineup_that_would_break_the_line_is_refused_with_the_way_to_write_it() {
        assert!(lineup_problem(&json!("   ")).is_some_and(|text| text.contains("lineup is empty")));
        assert!(lineup_problem(&json!("one\ntwo")).is_some_and(|text| text.contains("one line")));
        assert!(lineup_problem(&json!("bell\u{7}")).is_some_and(|text| text.contains("one line")));
        assert!(
            lineup_problem(&json!("text \u{202e}turned around"))
                .is_some_and(|text| text.contains("hidden character"))
        );
        assert!(
            lineup_problem(&json!("all done. green light"))
                .is_some_and(|text| text.contains("leave out \"green light\""))
        );
        assert!(
            lineup_problem(&json!("100x-solo: single agent enforced; Sonnet"))
                .is_some_and(|text| text.contains("only the middle of the line"))
        );
        assert!(lineup_problem(&json!(42)).is_some_and(|text| text.contains("lineup is empty")));
        assert!(lineup_problem(&Value::Null).is_some_and(|text| text.contains("lineup is empty")));
    }

    #[test]
    fn the_lineup_limit_counts_characters_as_a_reader_counts_them() {
        let longest = "x".repeat(LINEUP_MAX);
        assert_eq!(lineup_problem(&json!(longest)), None);
        let too_long = "x".repeat(LINEUP_MAX + 1);
        assert!(
            lineup_problem(&json!(too_long))
                .is_some_and(|text| text.contains("101 characters, and 100 is the most"))
        );
        let emoji = "😀".repeat(LINEUP_MAX);
        assert_eq!(lineup_problem(&json!(emoji)), None);
        let more = "😀".repeat(LINEUP_MAX + 1);
        assert!(
            lineup_problem(&json!(more))
                .is_some_and(|text| text.contains("101 characters, and 100 is the most"))
        );
        for dashed in [
            "red\u{2011}light",
            "green\u{2013}light run",
            "Yellow \u{2014} light",
        ] {
            assert!(
                lineup_problem(&json!(dashed)).is_some_and(|text| text.contains("leave out")),
                "{dashed} is a light word"
            );
        }
    }

    #[test]
    fn a_hand_written_lineup_is_cut_or_left_out() {
        assert_eq!(
            shown_lineup(&json!("a\n\tb \u{7} c")),
            Some("a b c".to_owned())
        );
        assert_eq!(
            shown_lineup(&json!("zero\u{200b}width\u{feff}")),
            Some("zero width".to_owned())
        );
        assert_eq!(shown_lineup(&json!("all green light")), None);
        assert_eq!(shown_lineup(&json!("100x: pasted whole line")), None);
        assert_eq!(shown_lineup(&json!("red\u{200b}light ahead")), None);
        assert_eq!(shown_lineup(&json!("red\u{2011}light")), None);
        for bad in [
            Value::Null,
            json!(42),
            json!(["a"]),
            json!(""),
            json!("  \n "),
        ] {
            assert_eq!(shown_lineup(&bad), None);
        }
        let long = shown_lineup(&json!("x".repeat(5000))).expect("shown");
        assert_eq!(long.chars().count(), LINEUP_MAX);
        assert!(long.ends_with('…'));
        let emoji = shown_lineup(&json!("😀".repeat(150))).expect("shown");
        assert_eq!(emoji.chars().count(), LINEUP_MAX);
    }

    #[test]
    fn a_model_name_that_holds_a_light_word_is_not_shown() {
        assert_eq!(model_name("gpt\nRed - light"), "unnamed model");
        assert_eq!(
            model_name("  Claude\u{202e} Sonnet 5.5  "),
            "Claude Sonnet 5.5"
        );
    }
}
