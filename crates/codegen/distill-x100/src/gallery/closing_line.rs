// Modified for Distill by Samuel Fajreldines, 2026.
//! The last line of what `100x finish` prints (upstream `lib/closing-line.mjs`).

use std::fs;
use std::path::Path;

use chrono::DateTime;
use serde_json::Value;

use crate::config::load;
use crate::project::must_not_break::must_not_break_list;
use crate::project::{section, state_file};
use crate::review::spend::{ModelRuns, helper_models_since};
use crate::runlog::lineup::{cut_at, model_name, shown_lineup};
use crate::words::plural;

use super::look_first::{badge_words, look_tone, worst_reason};

/// `100x-solo: single agent enforced; 80% Sonnet-med, 20% Sonnet-max. green light, self-judged`
pub fn mode_name(entry: Option<&Value>, overnight: bool, grind: bool) -> &'static str {
    match entry
        .and_then(|entry| entry.get("mode"))
        .and_then(Value::as_str)
    {
        Some("solo") => "100x-solo",
        Some("mockup") => "100x-mockup",
        _ if overnight => "100x-overnight",
        _ if grind => "100x-grind",
        _ => "100x",
    }
}

fn staffing(entry: Option<&Value>, helpers: &[ModelRuns]) -> String {
    match entry
        .and_then(|entry| entry.get("mode"))
        .and_then(Value::as_str)
    {
        Some("solo") => return "single agent enforced".to_owned(),
        Some("mockup") => return "one agent".to_owned(),
        _ => {}
    }
    let runs = helpers.iter().map(|row| row.runs).sum::<usize>();
    if runs > 0 {
        plural(runs, "helper run")
    } else {
        "no helpers".to_owned()
    }
}

fn recorded(entry: Option<&Value>, helpers: &[ModelRuns]) -> String {
    let judge = entry
        .filter(|entry| entry.pointer("/review/status").and_then(Value::as_str) == Some("reviewed"))
        .and_then(|entry| entry.pointer("/review/model"))
        .and_then(Value::as_str)
        .map(model_name)
        .unwrap_or_default();
    match entry
        .and_then(|entry| entry.get("mode"))
        .and_then(Value::as_str)
    {
        Some("solo") => {
            return if judge.is_empty() {
                "model not recorded".to_owned()
            } else {
                format!("all work by {judge}")
            };
        }
        Some("mockup") => return "models not recorded".to_owned(),
        _ => {}
    }
    let mut parts = Vec::new();
    if !judge.is_empty() {
        parts.push(format!("judge {judge}"));
    }
    if !helpers.is_empty() {
        parts.push(
            helpers
                .iter()
                .map(|row| format!("{} x{}", model_name(&row.model), row.runs))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if parts.is_empty() {
        "models not recorded".to_owned()
    } else {
        parts.join("; ")
    }
}

/// The status, worked out from the run and never from the agent's words.
pub fn light_of(run: Option<&Value>) -> String {
    let entry = run.cloned().unwrap_or(Value::Null);
    let entry = if entry.is_object() {
        entry
    } else {
        Value::Null
    };
    let kind = worst_reason(
        &entry,
        entry.get("matrix"),
        &must_not_break_list(Some(&entry)),
    );
    let self_judged = entry.pointer("/review/status").and_then(Value::as_str) == Some("reviewed")
        && (entry
            .pointer("/review/sameAsBuilder")
            .and_then(Value::as_bool)
            == Some(true)
            || entry.get("mode").and_then(Value::as_str) == Some("solo"));
    let suffix = if self_judged { ", self-judged" } else { "" };
    let why = |words: &str| format!(": {}", words.to_lowercase());
    let found = kind.is_some()
        && look_tone(
            &entry,
            entry.get("matrix"),
            &must_not_break_list(Some(&entry)),
        ) == "bad";
    if entry.get("verdict").and_then(Value::as_str) == Some("dud") {
        return if found {
            format!(
                "red light{}",
                why(badge_words(kind.unwrap_or_default()).unwrap_or(""))
            )
        } else {
            "red light: needs work".to_owned()
        };
    }
    if let Some(kind) = kind {
        let color = if found { "red" } else { "yellow" };
        return format!("{color} light{}", why(badge_words(kind).unwrap_or("")));
    }
    if entry.get("mode").and_then(Value::as_str) == Some("mockup") {
        return "yellow light: nobody judged it".to_owned();
    }
    match entry.get("verdict").and_then(Value::as_str) {
        Some("fine") => format!("yellow light: called fine{suffix}"),
        Some("ship") => format!("green light{suffix}"),
        _ => "yellow light: no clear verdict".to_owned(),
    }
}

/// The line, from the run and the facts about it that the files hold.
pub fn closing_line(
    entry: Option<&Value>,
    helpers: &[ModelRuns],
    overnight: bool,
    grind: bool,
) -> String {
    let lineup_value = entry
        .and_then(|entry| entry.get("lineup"))
        .cloned()
        .unwrap_or(Value::Null);
    let lineup = shown_lineup(&lineup_value)
        .map(|said| said.trim_end_matches(['.', ' ']).to_owned())
        .filter(|said| !said.is_empty())
        .unwrap_or_else(|| cut_at(&recorded(entry, helpers), 100));
    let stop = if lineup.ends_with('…') { "" } else { "." };
    format!(
        "{}: {}; {lineup}{stop} {}",
        mode_name(entry, overnight, grind),
        staffing(entry, helpers),
        light_of(entry)
    )
}

/// The line for a finished run in a project folder. A file that cannot be read counts
/// as nothing there, so a line is always printed.
pub fn closing_line_of(root: &Path, entry: Option<&Value>, global: &Path) -> String {
    let modifiers = fs::read_to_string(state_file(root, &["project.md"]))
        .map(|text| section(&text, "Modifiers"))
        .unwrap_or_default();
    let grind = load(root, global).ok().and_then(|loaded| {
        loaded
            .effective
            .pointer("/review/grind")
            .and_then(Value::as_bool)
    }) == Some(true);
    let since = entry
        .and_then(|entry| entry.get("startedAt"))
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp_millis())
        .unwrap_or(i64::MIN);
    let helpers = helper_models_since(root, since);
    let overnight = regex::Regex::new(r"(?i)\bMode:\s*overnight\b")
        .expect("valid mode regex")
        .is_match(&modifiers);
    let grind = grind
        || regex::Regex::new(r"(?i)\bGrind:\s*yes\b")
            .expect("valid grind regex")
            .is_match(&modifiers);
    closing_line(entry, &helpers, overnight, grind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHECK: &str = r#"{"kind":"main-flow","status":"pass"}"#;
    fn solo() -> Value {
        json!({
            "mode": "solo",
            "verdict": "ship",
            "mustNotBreak": [serde_json::from_str::<Value>(CHECK).expect("check")],
            "review": { "status": "reviewed", "model": "Claude Sonnet 5.5", "solo": true, "sameAsBuilder": true, "rounds": { "lastReady": true } }
        })
    }
    fn normal() -> Value {
        json!({
            "verdict": "ship",
            "mustNotBreak": [serde_json::from_str::<Value>(CHECK).expect("check")],
            "review": { "status": "reviewed", "model": "muse-wonder-1.0", "rounds": { "lastReady": true } }
        })
    }

    #[test]
    fn the_light_is_earned_green_only_for_a_ship_run_a_judge_did_not_refuse() {
        let cases: Vec<(Value, &str)> = vec![
            (normal(), "green light"),
            (solo(), "green light, self-judged"),
            (
                json!({ "verdict": "banana", "mustNotBreak": [serde_json::from_str::<Value>(CHECK).unwrap()], "review": { "status": "reviewed", "rounds": { "lastReady": true } } }),
                "yellow light: no clear verdict",
            ),
            (
                json!({ "verdict": "dud", "mustNotBreak": [], "review": { "status": "reviewed", "rounds": { "lastReady": true } } }),
                "red light: needs work",
            ),
            (
                json!({ "verdict": "ship", "mustNotBreak": [], "review": { "status": "reviewed", "rounds": { "lastReady": false } } }),
                "red light: judge said no",
            ),
            (
                json!({ "verdict": "ship", "mustNotBreak": [], "review": { "status": "reviewed", "rounds": { "lastReady": null } } }),
                "yellow light: no ship answer",
            ),
            (
                json!({ "verdict": "ship", "mustNotBreak": [{ "kind": "main-flow", "status": "fail" }], "review": { "status": "reviewed", "rounds": { "lastReady": true } } }),
                "red light: check failed",
            ),
            (
                json!({ "verdict": "ship", "mustNotBreak": [], "review": { "status": "reviewed", "rounds": { "lastReady": true } } }),
                "yellow light: no check",
            ),
            (
                json!({ "verdict": "ship", "mustNotBreak": [serde_json::from_str::<Value>(CHECK).unwrap()], "review": { "status": "unreviewed", "note": "no second model" } }),
                "yellow light: no judge",
            ),
            (
                json!({ "verdict": "fine", "mustNotBreak": [serde_json::from_str::<Value>(CHECK).unwrap()], "review": { "status": "reviewed", "rounds": { "lastReady": true } } }),
                "yellow light: called fine",
            ),
            (
                json!({ "mode": "mockup", "verdict": "ship", "mustNotBreak": [], "review": { "status": "unreviewed" } }),
                "yellow light: nobody judged it",
            ),
            (
                json!({ "verdict": "ship", "mustNotBreak": [serde_json::from_str::<Value>(CHECK).unwrap()], "matrix": { "totals": { "broken": 3 }, "viewports": 15 }, "review": { "status": "reviewed", "rounds": { "lastReady": true } } }),
                "red light: broken screens",
            ),
        ];
        for (entry, light) in cases {
            assert_eq!(light_of(Some(&entry)), light, "{entry}");
        }
        assert_eq!(light_of(None), "yellow light: no judge");
        assert_eq!(light_of(Some(&json!({}))), "yellow light: no judge");
    }

    #[test]
    fn a_solo_run_says_one_agent_and_a_normal_run_names_the_helpers() {
        assert_eq!(
            closing_line(Some(&solo()), &[], false, false),
            "100x-solo: single agent enforced; all work by Claude Sonnet 5.5. green light, self-judged"
        );
        assert_eq!(
            closing_line(Some(&normal()), &[], false, false),
            "100x: no helpers; judge muse-wonder-1.0. green light"
        );
        assert_eq!(
            closing_line(
                Some(&normal()),
                &[ModelRuns {
                    model: "m".to_owned(),
                    runs: 1
                }],
                false,
                false
            ),
            "100x: 1 helper run; judge muse-wonder-1.0; m x1. green light"
        );
        let no_judge =
            json!({ "mode": "mockup", "verdict": "ship", "review": { "status": "unreviewed" } });
        assert_eq!(
            closing_line(Some(&no_judge), &[], false, false),
            "100x-mockup: one agent; models not recorded. yellow light: nobody judged it"
        );
    }

    #[test]
    fn the_mode_and_the_lineup_come_before_the_light() {
        assert_eq!(
            closing_line(Some(&normal()), &[], true, true),
            "100x-overnight: no helpers; judge muse-wonder-1.0. green light"
        );
        let mut run = solo();
        run["lineup"] = json!("shipped, green light");
        assert_eq!(
            closing_line(Some(&run), &[], false, false),
            "100x-solo: single agent enforced; all work by Claude Sonnet 5.5. green light, self-judged"
        );
        let mut run = solo();
        run["lineup"] = json!("a\nb");
        assert!(closing_line(Some(&run), &[], false, false).contains("; a b. green light"));
        let mut run = solo();
        run["lineup"] = json!("x".repeat(5000));
        assert!(closing_line(Some(&run), &[], false, false).len() < 200);
    }

    #[test]
    fn a_lineup_that_is_only_dots_says_nothing_and_the_recorded_words_are_used() {
        let mut run = solo();
        run["lineup"] = json!("...");
        assert_eq!(
            closing_line(Some(&run), &[], false, false),
            "100x-solo: single agent enforced; all work by Claude Sonnet 5.5. green light, self-judged"
        );
    }

    #[test]
    fn a_missing_run_still_prints_a_line() {
        assert_eq!(
            closing_line(None, &[], false, false),
            "100x: no helpers; models not recorded. yellow light: no judge"
        );
    }

    #[test]
    fn a_cut_lineup_ends_in_the_ellipsis_with_no_full_stop_after_it() {
        let mut run = solo();
        run["lineup"] = json!(format!("{} {}", "w".repeat(98), "w".repeat(20)));
        assert_eq!(
            closing_line(Some(&run), &[], false, false),
            format!(
                "100x-solo: single agent enforced; {}… green light, self-judged",
                "w".repeat(98)
            )
        );
    }

    #[test]
    fn the_project_file_and_the_setting_choose_overnight_and_grind() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        let global = temp.path().join("global");
        let line = |modifiers: &str| {
            std::fs::write(
                root.join(".100x/project.md"),
                format!("# Demo\n\n## Brief\na brief\n\n## Modifiers\n{modifiers}\n\n## Pre-flight\nnone\n"),
            )
            .expect("project");
            closing_line_of(&root, Some(&normal()), &global)
                .split(':')
                .next()
                .unwrap_or("")
                .to_owned()
        };
        assert_eq!(line("none"), "100x");
        assert_eq!(line("Mode: overnight. 3 versions."), "100x-overnight");
        assert_eq!(line("Grind: yes"), "100x-grind");
    }
}
