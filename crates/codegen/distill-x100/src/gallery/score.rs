// Modified for Distill by Samuel Fajreldines, 2026.
//! The facts a card is ranked on (upstream `lib/score.mjs`).

use std::cmp::Ordering;

use serde_json::Value;

use crate::project::must_not_break::must_not_break_outcome;
use crate::runlog::runfile::modern;

use super::registry::parse_ms;

fn verdict_rank(verdict: Option<&str>) -> i32 {
    match verdict {
        Some("ship") => 0,
        Some("fine") => 1,
        Some("dud") => 2,
        _ => 3,
    }
}

fn outcome_rank(outcome: &str) -> i32 {
    match outcome {
        "pass" => 0,
        "skipped" | "none" => 1,
        "fail" => 2,
        _ => 1,
    }
}

fn integer(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0).then_some(number as i64)
}

fn count(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn unmeasured(value: Option<f64>) -> f64 {
    value.unwrap_or(f64::INFINITY)
}

fn at<'a>(entry: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(entry, |node, key| node.get(*key))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub mockup: bool,
    pub verdict: Option<String>,
    pub unbacked: bool,
    pub refused: bool,
    pub must_not_break: String,
    pub broken: Option<f64>,
    pub weak: Option<f64>,
    pub reviewed: bool,
    pub polish: i64,
}

/// The facts a card is ranked on, in the order they decide.
pub fn facts_of(entry: &Value) -> Facts {
    let entry = modern(entry);
    let reviewed = at(&entry, &["review", "status"]).and_then(Value::as_str) == Some("reviewed");
    let must_not_break = must_not_break_outcome(Some(&entry));
    let matrix = entry.get("matrix").filter(|value| !value.is_null());
    Facts {
        mockup: entry.get("mode").and_then(Value::as_str) == Some("mockup"),
        verdict: entry
            .get("verdict")
            .and_then(Value::as_str)
            .map(str::to_owned),
        unbacked: !reviewed && must_not_break != "pass",
        refused: at(&entry, &["review", "rounds", "lastReady"]) == Some(&Value::Bool(false)),
        must_not_break: must_not_break.to_owned(),
        broken: matrix.and_then(|matrix| count(at(matrix, &["totals", "broken"]))),
        weak: matrix.and_then(|matrix| count(at(matrix, &["totals", "weak"]))),
        reviewed,
        polish: integer(entry.get("polishPasses")).unwrap_or(0),
    }
}

fn cmp_i64(a: i64, b: i64) -> Ordering {
    a.cmp(&b)
}

fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// The order the page shows: verdict first, then the measured facts, the proof, and
/// only then the clock.
pub fn compare_entries(a: &Value, b: &Value) -> Ordering {
    let x = facts_of(a);
    let y = facts_of(b);
    let pairs = [
        cmp_i64(x.mockup as i64, y.mockup as i64),
        cmp_i64(
            verdict_rank(x.verdict.as_deref()) as i64,
            verdict_rank(y.verdict.as_deref()) as i64,
        ),
        cmp_i64(x.unbacked as i64, y.unbacked as i64),
        cmp_i64(x.refused as i64, y.refused as i64),
        cmp_i64(
            outcome_rank(&x.must_not_break) as i64,
            outcome_rank(&y.must_not_break) as i64,
        ),
        cmp_f64(unmeasured(x.broken), unmeasured(y.broken)),
        cmp_f64(unmeasured(x.weak), unmeasured(y.weak)),
        cmp_i64(y.reviewed as i64, x.reviewed as i64),
        cmp_i64(y.polish, x.polish),
    ];
    for pair in pairs {
        if pair != Ordering::Equal {
            return pair;
        }
    }
    let a_finished = a
        .get("finishedAt")
        .and_then(Value::as_str)
        .and_then(parse_ms);
    let b_finished = b
        .get("finishedAt")
        .and_then(Value::as_str)
        .and_then(parse_ms);
    match (a_finished, b_finished) {
        (Some(a), Some(b)) => cmp_i64(b, a),
        _ => Ordering::Equal,
    }
}

pub const RANKED_BY: &str = "Mockups come last, because no judge looks at one. The rest go by the builder's own word: ready to ship, then fine, then needs work. Inside each word, a run with some proof goes first: a judge looked at it, or its one thing that must not break was tested and held. A run with neither goes last. A run the judge said no to goes lower. After that come fewer broken things on screen, then more polish, then the newest.";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(id: &str, over: Value) -> Value {
        let mut base = json!({
            "id": id,
            "verdict": "ship",
            "mustNotBreak": [{ "kind": "screen-sizes", "status": "pass", "summary": "0 broken of 212" }],
            "matrix": { "totals": { "broken": 0, "weak": 5 } },
            "review": { "status": "reviewed" },
            "polishPasses": 3,
            "finishedAt": "2026-11-15T03:00:00Z"
        });
        if let (Some(base), Some(over)) = (base.as_object_mut(), over.as_object()) {
            for (key, value) in over {
                base.insert(key.clone(), value.clone());
            }
        }
        base
    }

    fn order(entries: &[Value]) -> Vec<String> {
        let mut entries = entries.to_vec();
        entries.sort_by(compare_entries);
        entries
            .iter()
            .map(|entry| entry["id"].as_str().unwrap_or("").to_owned())
            .collect()
    }

    #[test]
    fn the_verdict_decides_first_then_the_measured_facts_never_the_clock_alone() {
        let entries = [
            entry(
                "newest-but-failing",
                json!({ "mustNotBreak": [{ "kind": "numbers", "status": "fail", "summary": "3 of 40 fail" }], "finishedAt": "2026-11-15T07:00:00Z" }),
            ),
            entry("proved", json!({ "finishedAt": "2026-11-15T01:00:00Z" })),
            entry("fine-clean", json!({ "verdict": "fine" })),
            entry("dud", json!({ "verdict": "dud" })),
            entry(
                "check-skipped",
                json!({ "mustNotBreak": [{ "kind": "screen-sizes", "status": "skipped", "summary": "no phone available here" }] }),
            ),
        ];
        assert_eq!(
            order(&entries),
            [
                "proved",
                "check-skipped",
                "newest-but-failing",
                "fine-clean",
                "dud"
            ]
        );
    }

    #[test]
    fn fewer_broken_then_fewer_weak_findings_come_first() {
        let entries = [
            entry(
                "weak-9",
                json!({ "matrix": { "totals": { "broken": 0, "weak": 9 } } }),
            ),
            entry(
                "broken-2",
                json!({ "matrix": { "totals": { "broken": 2, "weak": 0 } } }),
            ),
            entry(
                "weak-1",
                json!({ "matrix": { "totals": { "broken": 0, "weak": 1 } } }),
            ),
            entry("no-screen", json!({ "matrix": null })),
        ];
        assert_eq!(
            order(&entries),
            ["weak-1", "weak-9", "broken-2", "no-screen"]
        );
    }

    #[test]
    fn reviewed_beats_unreviewed_then_more_polish_then_the_newer_run() {
        let entries = [
            entry("old", json!({ "finishedAt": "2026-11-14T03:00:00Z" })),
            entry(
                "unreviewed",
                json!({ "review": { "status": "unreviewed", "note": "off" } }),
            ),
            entry("polished", json!({ "polishPasses": 5 })),
            entry("new", json!({})),
        ];
        assert_eq!(order(&entries), ["polished", "new", "old", "unreviewed"]);
    }

    #[test]
    fn the_newest_run_wins_for_every_date_the_registry_accepts() {
        let dates = [
            entry("older-day", json!({ "finishedAt": "2026-11-15" })),
            entry("newer-day", json!({ "finishedAt": "2026-11-16" })),
        ];
        assert_eq!(order(&dates), ["newer-day", "older-day"]);
        let times = [
            entry("early", json!({ "finishedAt": "2026-11-15T03:00" })),
            entry("late", json!({ "finishedAt": "2026-11-15T05:00" })),
        ];
        assert_eq!(order(&times), ["late", "early"]);
    }

    #[test]
    fn an_old_single_check_and_a_list_of_checks_rank_the_same_way() {
        assert_eq!(
            facts_of(&entry(
                "a",
                json!({ "mustNotBreak": { "kind": "numbers", "status": "pass", "summary": "12 of 12" } })
            ))
            .must_not_break,
            "pass"
        );
        assert_eq!(
            facts_of(&entry(
                "b",
                json!({ "mustNotBreak": [{ "kind": "a", "status": "pass" }, { "kind": "b", "status": "fail" }] })
            ))
            .must_not_break,
            "fail"
        );
        let mut no_check = entry("c", json!({}));
        no_check
            .as_object_mut()
            .expect("object")
            .remove("mustNotBreak");
        assert_eq!(facts_of(&no_check).must_not_break, "none");
    }

    #[test]
    fn a_run_the_judge_refused_ranks_below_one_it_did_not_and_is_look_first() {
        let refused = entry(
            "refused",
            json!({ "review": { "status": "reviewed", "rounds": { "held": 3, "planned": 5, "lenses": ["code"], "lastReady": false } } }),
        );
        let fine = entry("fine", json!({ "verdict": "fine" }));
        assert_eq!(
            order(&[refused.clone(), entry("backed", json!({})), fine]),
            ["backed", "refused", "fine"]
        );
        assert_eq!(
            crate::gallery::look_first::decision(&entry("backed", json!({}))).as_deref(),
            Some("ship")
        );
        assert_eq!(
            crate::gallery::look_first::decision(&refused).as_deref(),
            Some("look")
        );
    }

    #[test]
    fn inside_a_verdict_a_run_nobody_backed_goes_last() {
        let no_judge = json!({ "review": { "status": "unreviewed", "note": "off" } });
        let no_check = json!({ "mustNotBreak": [] });
        let refused = json!({ "review": { "status": "reviewed", "rounds": { "held": 3, "planned": 5, "lenses": ["code"], "lastReady": false } } });
        let entries = [
            entry("unbacked", {
                let mut value = json!({ "finishedAt": "2026-11-15T09:00:00Z" });
                let (Some(object), Some(a), Some(b)) = (
                    value.as_object_mut(),
                    no_judge.as_object(),
                    no_check.as_object(),
                ) else {
                    unreachable!()
                };
                object.extend(a.clone());
                object.extend(b.clone());
                value
            }),
            entry("refused", refused),
            entry("judged-only", no_check.clone()),
            entry("checked-only", no_judge.clone()),
            entry("fine-backed", json!({ "verdict": "fine" })),
            entry("fine-unbacked", {
                let mut value = json!({ "verdict": "fine" });
                let (Some(object), Some(a), Some(b)) = (
                    value.as_object_mut(),
                    no_judge.as_object(),
                    no_check.as_object(),
                ) else {
                    unreachable!()
                };
                object.extend(a.clone());
                object.extend(b.clone());
                value
            }),
        ];
        assert_eq!(
            order(&entries),
            [
                "checked-only",
                "judged-only",
                "refused",
                "unbacked",
                "fine-backed",
                "fine-unbacked"
            ]
        );
    }

    #[test]
    fn a_mockup_ranks_after_every_built_and_judged_run() {
        let mockup = entry(
            "mockup",
            json!({ "mode": "mockup", "review": { "status": "unreviewed", "note": "by design" } }),
        );
        let refused = entry(
            "refused",
            json!({ "verdict": "fine", "review": { "status": "reviewed", "rounds": { "held": 3, "planned": 5, "lenses": ["code"], "lastReady": false } } }),
        );
        let dud = entry("dud", json!({ "verdict": "dud" }));
        assert_eq!(
            order(&[mockup, dud, refused, entry("backed", json!({}))]),
            ["backed", "refused", "dud", "mockup"]
        );
    }
}
