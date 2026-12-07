// Modified for Distill by Samuel Fajreldines, 2026.
//! What to look at first, and how far to trust a run (upstream `lib/look-first.mjs`).

use serde_json::Value;

use crate::project::must_not_break::{check_words, must_not_break_list};
use crate::runlog::runfile::modern;
use crate::words::plural;

pub const JUDGE_SAID_NO: &str = "The judge said NOT ready to ship";
pub const JUDGE_GAVE_NO_ANSWER: &str = "The judge never said whether it is ready to ship";

fn broken_words(matrix: &Value) -> String {
    let things = plural(
        matrix
            .pointer("/totals/broken")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as usize,
        "thing",
    );
    let viewports = matrix
        .get("viewports")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if viewports > 0.0 {
        format!(
            "{things} broken, counted across {}",
            plural(viewports as usize, "screen size")
        )
    } else {
        format!("{things} broken at some screen sizes")
    }
}

fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|head| head.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub kind: &'static str,
    pub text: String,
}

fn alerts_of(run: &Value, matrix: Option<&Value>, checks: &[&Value]) -> Vec<Alert> {
    let mockup = run.get("mode").and_then(Value::as_str) == Some("mockup");
    let mut items: Vec<Alert> = checks
        .iter()
        .filter(|check| check.get("status").and_then(Value::as_str) == Some("fail"))
        .map(|check| Alert {
            kind: "check-failed",
            text: format!("{} check FAILED", upper_first(&check_words(check).kind)),
        })
        .collect();
    if checks.is_empty() && !mockup {
        items.push(Alert {
            kind: "no-check",
            text: "No check was recorded for the one thing that must not break".to_owned(),
        });
    }
    if matrix
        .and_then(|matrix| matrix.pointer("/totals/broken"))
        .and_then(Value::as_f64)
        .is_some_and(|broken| broken > 0.0)
        && let Some(matrix) = matrix
    {
        items.push(Alert {
            kind: "broken",
            text: broken_words(matrix),
        });
    }
    let review = run.get("review");
    if review
        .and_then(|review| review.get("status"))
        .and_then(Value::as_str)
        != Some("reviewed")
    {
        if !mockup {
            items.push(Alert {
                kind: "no-judge",
                text: "No judge looked at it".to_owned(),
            });
        }
    } else if review
        .and_then(|review| review.get("rounds"))
        .and_then(|rounds| rounds.get("lastReady"))
        == Some(&Value::Bool(false))
    {
        items.push(Alert {
            kind: "judge-no",
            text: JUDGE_SAID_NO.to_owned(),
        });
    } else if review
        .and_then(|review| review.get("rounds"))
        .and_then(|rounds| rounds.get("lastReady"))
        == Some(&Value::Null)
    {
        items.push(Alert {
            kind: "no-answer",
            text: JUDGE_GAVE_NO_ANSWER.to_owned(),
        });
    }
    items
}

/// What the owner has to know before the good news, in the order they matter.
pub fn look_first(run: &Value, matrix: Option<&Value>, checks: &[&Value]) -> Vec<String> {
    alerts_of(run, matrix, checks)
        .into_iter()
        .map(|item| item.text)
        .collect()
}

const FOUND: [&str; 3] = ["check-failed", "judge-no", "broken"];

fn found_trouble(items: &[Alert]) -> bool {
    items.iter().any(|item| FOUND.contains(&item.kind))
}

/// The tone of the look-first box: bad when trouble was found, warn when only proof is missing.
pub fn look_tone(run: &Value, matrix: Option<&Value>, checks: &[&Value]) -> &'static str {
    if found_trouble(&alerts_of(run, matrix, checks)) {
        "bad"
    } else {
        "warn"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustLine {
    pub tone: &'static str,
    pub held: bool,
    pub text: String,
}

/// The one line a card carries about how far to trust a run.
pub fn trust_line(entry: &Value) -> TrustLine {
    let entry = modern(entry);
    let checks = must_not_break_list(Some(&entry));
    let found = alerts_of(&entry, entry.get("matrix"), &checks);
    let mut said: Vec<String> = Vec::new();
    if entry.get("mode").and_then(Value::as_str) == Some("mockup") {
        said.push("A mockup, nobody judged it".to_owned());
    }
    said.extend(found.iter().map(|item| item.text.clone()));
    if entry
        .pointer("/review/sameAsBuilder")
        .and_then(Value::as_bool)
        == Some(true)
    {
        if entry.pointer("/review/solo").and_then(Value::as_bool) == Some(true) {
            said.push(
                "A solo run: the model that built it judged it and no other model looked"
                    .to_owned(),
            );
        } else {
            said.push("The judge was the model that built it".to_owned());
        }
    }
    if said.is_empty() {
        return TrustLine {
            tone: "ok",
            held: false,
            text: "A judge looked at it, and the checks pass.".to_owned(),
        };
    }
    TrustLine {
        tone: if found_trouble(&found) { "bad" } else { "warn" },
        held: !found.is_empty(),
        text: format!("{}.", said.join(". ")),
    }
}

/// One verdict for a run, in one word. The builder's call stands while the proof holds.
pub fn decision(entry: &Value) -> Option<String> {
    let entry = modern(entry);
    let verdict = entry.get("verdict").and_then(Value::as_str);
    if verdict != Some("dud") && trust_line(&entry).held {
        Some("look".to_owned())
    } else {
        verdict.map(str::to_owned)
    }
}

const MAIN: [&str; 6] = [
    "check-failed",
    "judge-no",
    "no-answer",
    "broken",
    "no-judge",
    "no-check",
];

fn main_words(kind: &str, count: usize) -> String {
    match kind {
        "check-failed" => format!("a check failed on {count}"),
        "judge-no" => format!("the judge said no to {count}"),
        "no-answer" => format!("the judge gave no ship answer on {count}"),
        "broken" => format!("things broke on screen in {count}"),
        "no-judge" => format!("no judge looked at {count}"),
        "no-check" => format!("no check was recorded for {count}"),
        _ => String::new(),
    }
}

/// The most serious reason a run is on the list, or `None` when nothing is.
pub fn worst_reason(
    entry: &Value,
    matrix: Option<&Value>,
    checks: &[&Value],
) -> Option<&'static str> {
    let kinds: Vec<&str> = alerts_of(entry, matrix, checks)
        .iter()
        .map(|item| item.kind)
        .collect();
    MAIN.iter().find(|kind| kinds.contains(kind)).copied()
}

/// The reasons in the order a filter lists them when they tie.
pub const REASON_KINDS: [&str; 6] = MAIN;

/// What a card's badge says for that reason, in two or three words.
pub fn badge_words(kind: &str) -> Option<&'static str> {
    match kind {
        "check-failed" => Some("Check failed"),
        "judge-no" => Some("Judge said no"),
        "no-answer" => Some("No ship answer"),
        "broken" => Some("Broken screens"),
        "no-judge" => Some("No judge"),
        "no-check" => Some("No check"),
        _ => None,
    }
}

/// One line on why the runs to look at first are there. Empty when fewer than two.
pub fn held_back(entries: &[Value]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for entry in entries {
        if entry.get("mode").and_then(Value::as_str) == Some("mockup")
            || decision(entry).as_deref() != Some("look")
        {
            continue;
        }
        let Some(main) = worst_reason(
            entry,
            entry.get("matrix"),
            &must_not_break_list(Some(entry)),
        ) else {
            continue;
        };
        match counts.iter_mut().find(|(kind, _)| *kind == main) {
            Some((_, count)) => *count += 1,
            None => counts.push((main, 1)),
        }
    }
    if counts.iter().map(|(_, count)| count).sum::<usize>() < 2 {
        return String::new();
    }
    let mut said: Vec<(&str, usize)> = MAIN
        .iter()
        .filter_map(|kind| {
            counts
                .iter()
                .find(|(seen, _)| seen == kind)
                .map(|(_, count)| (*kind, *count))
        })
        .collect();
    said.sort_by(|a, b| b.1.cmp(&a.1));
    format!(
        "Why, the worst reason of each run: {}.",
        said.iter()
            .map(|(kind, count)| main_words(kind, *count))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(over: Value) -> Value {
        let mut base = json!({
            "verdict": "ship",
            "mustNotBreak": [{ "kind": "main-flow", "status": "pass" }],
            "review": { "status": "reviewed", "model": "muse-wonder-1.0", "rounds": { "lastReady": true } }
        });
        if let (Some(base), Some(over)) = (base.as_object_mut(), over.as_object()) {
            for (key, value) in over {
                base.insert(key.clone(), value.clone());
            }
        }
        base
    }

    #[test]
    fn the_light_is_earned_by_a_ship_run_a_judge_did_not_refuse() {
        assert_eq!(decision(&entry(json!({}))).as_deref(), Some("ship"));
        assert_eq!(
            decision(&entry(json!({ "verdict": "fine" }))).as_deref(),
            Some("fine")
        );
        assert_eq!(
            decision(&entry(json!({ "verdict": "dud" }))).as_deref(),
            Some("dud")
        );
        let refused =
            entry(json!({ "review": { "status": "reviewed", "rounds": { "lastReady": false } } }));
        assert_eq!(decision(&refused).as_deref(), Some("look"));
        assert_eq!(
            decision(&entry(json!({ "verdict": "fine", "review": { "status": "reviewed", "rounds": { "lastReady": false } } }))).as_deref(),
            Some("look")
        );
        assert_eq!(
            decision(&entry(json!({ "verdict": "dud", "review": { "status": "reviewed", "rounds": { "lastReady": false } } }))).as_deref(),
            Some("dud")
        );
        assert_eq!(
            decision(&entry(
                json!({ "review": { "status": "unreviewed", "note": "off" } })
            ))
            .as_deref(),
            Some("look")
        );
    }

    #[test]
    fn a_mockup_has_no_judge_by_design_so_its_verdict_stands() {
        let mockup = entry(
            json!({ "mode": "mockup", "review": { "status": "unreviewed", "note": "by design" } }),
        );
        assert_eq!(decision(&mockup).as_deref(), Some("ship"));
        assert_eq!(trust_line(&mockup).text, "A mockup, nobody judged it.");
    }

    #[test]
    fn the_trust_line_names_the_worst_proof_first() {
        let line = trust_line(&entry(
            json!({ "mustNotBreak": [{ "kind": "main-flow", "status": "fail" }] }),
        ));
        assert_eq!(line.tone, "bad");
        assert!(line.held);
        assert!(line.text.starts_with("Main flow check FAILED."));
        let line = trust_line(&entry(json!({ "review": { "status": "unreviewed" } })));
        assert_eq!(line.tone, "warn");
        assert!(line.held);
        assert_eq!(line.text, "No judge looked at it.");
        let line = trust_line(&entry(json!({})));
        assert_eq!(line.tone, "ok");
        assert!(!line.held);
        assert_eq!(line.text, "A judge looked at it, and the checks pass.");
    }

    #[test]
    fn a_self_judged_run_says_so() {
        let line = trust_line(&entry(
            json!({ "review": { "status": "reviewed", "sameAsBuilder": true, "solo": false } }),
        ));
        assert!(line.text.contains("The judge was the model that built it"));
        let solo = trust_line(&entry(
            json!({ "review": { "status": "reviewed", "sameAsBuilder": true, "solo": true } }),
        ));
        assert!(solo.text.contains("A solo run"));
    }

    #[test]
    fn the_worst_reason_is_the_most_serious_one_and_badges_name_it() {
        let run = entry(json!({
            "mustNotBreak": [{ "kind": "main-flow", "status": "fail" }],
            "review": { "status": "unreviewed" }
        }));
        assert_eq!(
            worst_reason(&run, run.get("matrix"), &must_not_break_list(Some(&run))),
            Some("check-failed")
        );
        assert_eq!(badge_words("check-failed"), Some("Check failed"));
        assert_eq!(badge_words("nope"), None);
    }

    #[test]
    fn held_back_counts_each_run_once_under_its_worst_reason() {
        let entries = [
            entry(json!({ "review": { "status": "unreviewed" } })),
            entry(json!({ "mustNotBreak": [{ "kind": "one", "status": "fail" }] })),
        ];
        let said = held_back(&entries);
        assert!(
            said.starts_with("Why, the worst reason of each run: "),
            "{said}"
        );
        assert!(said.contains("no judge looked at 1"), "{said}");
        assert!(said.contains("a check failed on 1"), "{said}");
        assert_eq!(held_back(&entries[..1]), "");
    }

    #[test]
    fn look_first_says_the_same_alerts_in_the_same_order() {
        let run = entry(json!({
            "mustNotBreak": [{ "kind": "main-flow", "status": "fail" }, { "kind": "numbers", "status": "pass" }],
            "matrix": { "totals": { "broken": 3 }, "viewports": 15 },
            "review": { "status": "reviewed", "rounds": { "lastReady": false } }
        }));
        assert_eq!(
            look_first(&run, run.get("matrix"), &must_not_break_list(Some(&run))),
            vec![
                "Main flow check FAILED".to_owned(),
                "3 things broken, counted across 15 screen sizes".to_owned(),
                "The judge said NOT ready to ship".to_owned()
            ]
        );
        assert_eq!(
            look_tone(&run, run.get("matrix"), &must_not_break_list(Some(&run))),
            "bad"
        );
    }

    #[test]
    fn with_a_fully_backed_run_the_trust_line_is_ok() {
        let run = entry(json!({}));
        let trust = trust_line(&run);
        assert_eq!(trust.tone, "ok");
        assert!(!trust.held);
        assert_eq!(decision(&run).as_deref(), Some("ship"));
    }
}
