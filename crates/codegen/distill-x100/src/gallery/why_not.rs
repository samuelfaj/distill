// Modified for Distill by Samuel Fajreldines, 2026.
//! The reasons a judge refused a run (upstream `lib/why-not.mjs`).

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::review::core::{parse_findings, parse_triage};
use crate::words::clip_words;

use super::run_dir::run_dir;

fn read(file: &Path) -> String {
    let Ok(bytes) = fs::read(file) else {
        return String::new();
    };
    String::from_utf8_lossy(&bytes).into_owned()
}

fn state_words(decision: Option<&str>) -> &'static str {
    match decision {
        Some("accept") => "fixed",
        Some("defer") => "left",
        Some("reject") => "disagreed",
        _ => "left",
    }
}

fn standing(state: &str) -> i32 {
    match state {
        "left" => 0,
        "fixed" => 1,
        "disagreed" => 2,
        _ => 0,
    }
}

fn severity_rank(severity: &str) -> i32 {
    match severity {
        "blocker" => 0,
        "major" => 1,
        _ => 2,
    }
}

/// A card has less room than a line of chat, so it shows fewer and opens the rest in place.
pub const SHOWN: usize = 3;
pub const ON_CARD: usize = 2;
/// A reason keeps up to this many characters, and a card cuts it at a word past `SHORT`.
pub const TITLE: usize = 240;
pub const SHORT: usize = 140;

/// What a run says when the judge said no and its findings name nothing big.
pub const NO_BIG_FINDING: &str = "The judge left no big finding on record";

fn top_change_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)^\s*(?:[-*]\s*)?\**(?:what is the )?(?:single )?most valuable change\**\s*(?:[:?\u{2013}\u{2014}-]|is to\b|is\b)\s*\**(.+?)\s*$",
        )
        .expect("valid top change regex")
    })
}

/// The judge's one line, cut to one line without marks or trailing punctuation.
fn clip(text: &str, max: usize) -> String {
    let stripped = regex::Regex::new(r"[`*]")
        .expect("valid mark regex")
        .replace_all(text, "");
    let line = regex::Regex::new(r"\s+")
        .expect("valid space regex")
        .replace_all(&stripped, " ");
    let line = regex::Regex::new(r"[\s.:;,]+$")
        .expect("valid tail regex")
        .replace_all(&line, "");
    let line = line.trim();
    if line.encode_utf16().count() <= max {
        return line.to_owned();
    }
    let cut = take_utf16(line, max);
    let cut = regex::Regex::new(r"\s+\S*$")
        .expect("valid cut regex")
        .replace(&cut, "");
    format!("{cut}…")
}

/// The first `max` UTF-16 units, as JS `slice` counts a string. A cut through
/// a surrogate pair leaves U+FFFD, since a Rust string cannot hold half of one.
fn take_utf16(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if units + width > max {
            if units < max {
                out.push('\u{FFFD}');
            }
            break;
        }
        units += width;
        out.push(character);
    }
    out
}

fn last_round(review: &Path) -> Option<Value> {
    let bytes = fs::read(review.join("rounds.json")).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let state: Value = serde_json::from_str(&text).ok()?;
    state
        .get("entries")
        .and_then(Value::as_array)
        .and_then(|entries| entries.last().cloned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    pub title: String,
    pub state: String,
}

/// Why the last judge said NOT ready to ship, in the judge's own words.
pub fn why_not_ready(state_dir: &Path, limit: Option<usize>) -> Vec<Reason> {
    let review = state_dir.join("review");
    let Some(last) = last_round(&review) else {
        return Vec::new();
    };
    if last.get("ready") != Some(&Value::Bool(false)) {
        return Vec::new();
    }
    let slot = last
        .get("slot")
        .and_then(Value::as_i64)
        .map(|slot| slot.to_string())
        .unwrap_or_default();
    let closed = review.join(format!("round-{slot}"));
    let base = if closed.exists() { closed } else { review };
    let findings = read(&base.join("findings.md"));
    let triage = parse_triage(&read(&base.join("triage.md")));
    let mut reasons: Vec<(Reason, i32, usize)> = parse_findings(&findings)
        .findings
        .into_iter()
        .filter(|finding| matches!(finding.severity.as_str(), "blocker" | "major"))
        .enumerate()
        .map(|(order, finding)| {
            let state = state_words(triage.get(&finding.id).map(|entry| entry.decision.as_str()));
            (
                Reason {
                    title: clip(&finding.title, TITLE),
                    state: state.to_owned(),
                },
                severity_rank(&finding.severity),
                order,
            )
        })
        .collect();
    reasons.sort_by(|a, b| {
        standing(&a.0.state)
            .cmp(&standing(&b.0.state))
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    if let Some(limit) = limit {
        reasons.truncate(limit);
    }
    let reasons: Vec<Reason> = reasons.into_iter().map(|(reason, _, _)| reason).collect();
    if !reasons.is_empty() {
        return reasons;
    }
    if findings.trim().is_empty() {
        return Vec::new();
    }
    match top_change_re().captures(&findings) {
        Some(hit) => vec![Reason {
            title: clip(&hit[1], TITLE),
            state: "wanted".to_owned(),
        }],
        None => vec![Reason {
            title: NO_BIG_FINDING.to_owned(),
            state: "none".to_owned(),
        }],
    }
}

fn after_words(state: &str) -> &'static str {
    match state {
        "left" => "left for later",
        "fixed" => "fixed, not checked again",
        "disagreed" => "the builder disagreed",
        _ => "",
    }
}

/// One reason as the words that name it and the words that say what became of it.
pub fn reason_parts(reason: &Reason, max: Option<usize>) -> (String, String) {
    let max = max.unwrap_or(usize::MAX);
    if reason.state == "wanted" {
        return (
            format!("The judge's top change: {}", clip_words(&reason.title, max)),
            String::new(),
        );
    }
    (
        clip_words(&reason.title, max),
        after_words(&reason.state).to_owned(),
    )
}

fn every(count: usize) -> String {
    if count == 2 {
        "Both reasons were".to_owned()
    } else {
        format!("All {count} reasons were")
    }
}

/// When every reason in a list ended the same way, the list says it once.
pub fn shared_state(reasons: &[Reason]) -> String {
    if reasons.len() < 2
        || !reasons
            .iter()
            .all(|reason| reason.state == reasons[0].state)
    {
        return String::new();
    }
    let count = reasons.len();
    match reasons[0].state.as_str() {
        "left" => format!("{} left for later.", every(count)),
        "fixed" => format!(
            "{} fixed since. {} checked again.",
            every(count),
            if count == 2 {
                "Neither was"
            } else {
                "None was"
            }
        ),
        "disagreed" => format!(
            "The builder disagreed with {}.",
            if count == 2 {
                "both reasons".to_owned()
            } else {
                format!("all {count} reasons")
            }
        ),
        _ => String::new(),
    }
}

pub struct ShownReasons {
    pub first: Vec<Reason>,
    pub rest: Vec<Reason>,
    pub more: usize,
}

/// The reasons shown first, and the ones left over.
pub fn shown_reasons(reasons: &[Reason], shown: usize) -> ShownReasons {
    ShownReasons {
        first: reasons.iter().take(shown).cloned().collect(),
        rest: reasons.iter().skip(shown).cloned().collect(),
        more: reasons.len().saturating_sub(shown),
    }
}

/// One reason as a line of text.
pub fn reason_text(reason: &Reason, max: Option<usize>) -> String {
    let (title, after) = reason_parts(reason, max);
    if after.is_empty() {
        title
    } else {
        format!("{title} ({after})")
    }
}

/// The reasons a run carries, wherever they came from.
pub fn reasons_for(entry: &Value) -> Vec<Reason> {
    let last_ready = entry.pointer("/review/rounds/lastReady");
    if last_ready != Some(&Value::Bool(false)) {
        return Vec::new();
    }
    if let Some(stored) = entry
        .pointer("/review/rounds/why")
        .and_then(Value::as_array)
        .filter(|stored| !stored.is_empty())
    {
        return stored
            .iter()
            .map(|reason| Reason {
                title: reason
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                state: reason
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
            .collect();
    }
    let read = if entry.get("path").and_then(Value::as_str).is_some() {
        why_not_ready(&run_dir(entry), None)
    } else {
        Vec::new()
    };
    if read.is_empty() {
        vec![Reason {
            title: NO_BIG_FINDING.to_owned(),
            state: "none".to_owned(),
        }]
    } else {
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reasons_are_read_from_the_closed_round_and_triage_names_what_became_of_them() {
        let temp = tempfile::tempdir().expect("tempdir");
        let review = temp.path().join("review");
        let closed = review.join("round-2");
        std::fs::create_dir_all(&closed).expect("round");
        std::fs::write(
            review.join("rounds.json"),
            json!({ "entries": [{ "slot": 1, "ready": true }, { "slot": 2, "ready": false }] })
                .to_string(),
        )
        .expect("rounds");
        std::fs::write(
            closed.join("findings.md"),
            "### F1 [major] The menu overflows on a phone\n\n### F2 [blocker] The save button does nothing\n\n### F3 [minor] A nit\n",
        )
        .expect("findings");
        std::fs::write(
            closed.join("triage.md"),
            "F1\tdefer\tleave for later\nF2\taccept\tfixed in abc1234\n",
        )
        .expect("triage");
        let reasons = why_not_ready(temp.path(), None);
        assert_eq!(
            reasons,
            vec![
                Reason {
                    title: "The menu overflows on a phone".to_owned(),
                    state: "left".to_owned()
                },
                Reason {
                    title: "The save button does nothing".to_owned(),
                    state: "fixed".to_owned()
                },
            ]
        );
        assert_eq!(shared_state(&reasons), "");
    }

    #[test]
    fn a_judge_that_said_no_with_no_big_finding_keeps_one_plain_line() {
        let temp = tempfile::tempdir().expect("tempdir");
        let review = temp.path().join("review");
        std::fs::create_dir_all(&review).expect("review");
        std::fs::write(
            review.join("rounds.json"),
            json!({ "entries": [{ "slot": 1, "ready": false }] }).to_string(),
        )
        .expect("rounds");
        std::fs::write(
            review.join("findings.md"),
            "Single most valuable change: make the first screen say what the app is.\n",
        )
        .expect("findings");
        assert_eq!(
            why_not_ready(temp.path(), None),
            vec![Reason {
                title: "make the first screen say what the app is".to_owned(),
                state: "wanted".to_owned()
            }]
        );
        std::fs::write(review.join("findings.md"), "No findings worth naming.\n")
            .expect("findings");
        assert_eq!(
            why_not_ready(temp.path(), None),
            vec![Reason {
                title: NO_BIG_FINDING.to_owned(),
                state: "none".to_owned()
            }]
        );
    }

    #[test]
    fn a_run_the_judge_did_not_refuse_has_no_reasons_and_a_stored_list_is_used() {
        let empty = json!({ "review": { "status": "reviewed", "rounds": { "lastReady": true } } });
        assert!(reasons_for(&empty).is_empty());
        let stored = json!({ "review": { "status": "reviewed", "rounds": { "lastReady": false, "why": [{ "title": "A blocker", "state": "left" }] } } });
        assert_eq!(
            reasons_for(&stored),
            vec![Reason {
                title: "A blocker".to_owned(),
                state: "left".to_owned()
            }]
        );
        let refused =
            json!({ "review": { "status": "reviewed", "rounds": { "lastReady": false } } });
        assert_eq!(
            reasons_for(&refused),
            vec![Reason {
                title: NO_BIG_FINDING.to_owned(),
                state: "none".to_owned()
            }]
        );
    }

    #[test]
    fn a_wanted_reason_reads_as_the_judges_top_change_and_a_cut_keeps_the_state() {
        let wanted = Reason {
            title: "Make the lamp brighter".to_owned(),
            state: "wanted".to_owned(),
        };
        assert_eq!(
            reason_parts(&wanted, None),
            (
                "The judge's top change: Make the lamp brighter".to_owned(),
                String::new()
            )
        );
        assert_eq!(
            reason_text(&wanted, None),
            "The judge's top change: Make the lamp brighter"
        );
        let left = Reason {
            title: "A problem".to_owned(),
            state: "left".to_owned(),
        };
        assert_eq!(reason_text(&left, None), "A problem (left for later)");
        assert_eq!(
            shared_state(&[left.clone(), left]),
            "Both reasons were left for later."
        );
        let fixed = Reason {
            title: "A problem".to_owned(),
            state: "fixed".to_owned(),
        };
        assert_eq!(
            shared_state(&[fixed.clone(), fixed.clone()]),
            "Both reasons were fixed since. Neither was checked again."
        );
        let more = vec![fixed.clone(), fixed.clone(), fixed];
        assert_eq!(
            shared_state(&more),
            "All 3 reasons were fixed since. None was checked again."
        );
    }

    #[test]
    fn shown_reasons_splits_the_first_few_from_the_rest() {
        let reasons: Vec<Reason> = (0..4)
            .map(|index| Reason {
                title: format!("r{index}"),
                state: "left".to_owned(),
            })
            .collect();
        let shown = shown_reasons(&reasons, 2);
        assert_eq!(shown.first.len(), 2);
        assert_eq!(shown.rest.len(), 2);
        assert_eq!(shown.more, 2);
    }

    #[test]
    fn a_title_is_cut_by_utf16_units_as_js_slice_counts_them() {
        assert_eq!(clip("😀abc", 4), "😀ab…");
        assert_eq!(clip("😀😀", 3), "😀\u{FFFD}…");
        assert_eq!(clip("plain", 5), "plain");
    }

    #[test]
    fn a_non_utf8_byte_in_a_judge_file_is_replaced_not_dropped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let findings = temp.path().join("findings.md");
        std::fs::write(&findings, b"# Findings\n- caf\xe9\n").expect("findings");
        assert_eq!(read(&findings), "# Findings\n- caf\u{FFFD}\n");
        let review = temp.path().join("review");
        std::fs::create_dir_all(&review).expect("review");
        std::fs::write(
            review.join("rounds.json"),
            b"{\"entries\":[{\"ready\":false,\"slot\":2,\"note\":\"\xff\"}]}",
        )
        .expect("rounds");
        assert_eq!(
            last_round(&review)
                .as_ref()
                .and_then(|round| round.get("slot")),
            Some(&json!(2))
        );
    }
}
