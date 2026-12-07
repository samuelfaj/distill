// Modified for Distill by Samuel Fajreldines, 2026.
//! The must-not-break checks a run records, and whether their evidence backs them.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::{matrices, state_file, target_is_ours, target_matches_run};

pub const CHECK_STATUS: [&str; 3] = ["pass", "fail", "skipped"];
pub const MAX_CHECKS: usize = 2;

// JavaScript's `^` in multiline mode also follows a lone `\r`, U+2028 and U+2029.
fn red_count() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\r\n\u{2028}\u{2029}])\s*(?:ℹ|#)\s*fail\s+(\d+)\b")
            .expect("valid regex")
    })
}

fn red_line() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|[\r\n\u{2028}\u{2029}])FAIL\s+\S").expect("valid regex"))
}

fn present(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

fn is_kind(kind: &str) -> bool {
    let mut parts = kind.split('-');
    let first = parts.next().unwrap_or_default();
    let mut chars = first.chars();
    let Some(head) = chars.next() else {
        return false;
    };
    if !head.is_ascii_lowercase() || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        return false;
    }
    parts.all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

/// run.json holds one check as an object, or two as a list.
pub fn must_not_break_list(run: Option<&Value>) -> Vec<&Value> {
    let Some(value) = run.and_then(|run| run.get("mustNotBreak")) else {
        return Vec::new();
    };
    match value {
        Value::Array(items) => items.iter().filter(|item| item.is_object()).collect(),
        Value::Object(_) => vec![value],
        _ => Vec::new(),
    }
}

pub fn must_not_break_file(root: &Path, kind: &str) -> PathBuf {
    state_file(root, &["must-not-break", &format!("{kind}.txt")])
}

fn output_text(root: &Path, kind: &str) -> Option<String> {
    let bytes = std::fs::read(must_not_break_file(root, kind)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn field<'a>(check: &'a Value, name: &str) -> Option<&'a Value> {
    check.get(name)
}

fn started_millis(matrix: &Value) -> Option<i64> {
    let text = matrix.get("startedAt").and_then(Value::as_str)?;
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|date| date.timestamp_millis())
}

fn target(matrix: &Value) -> &str {
    matrix
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn label(check: &Value) -> String {
    if present(field(check, "kind")) {
        format!(
            "the must-not-break check \"{}\"",
            field(check, "kind")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )
    } else {
        "the must-not-break check".to_owned()
    }
}

fn check_one(
    root: &Path,
    global: &Path,
    check: &Value,
    after: i64,
    run: Option<&Value>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let label = label(check);
    let kind = field(check, "kind");
    if !present(kind) || !is_kind(kind.and_then(Value::as_str).unwrap_or_default()) {
        errors.push(format!("{label}. The kind must be one lowercase word, hyphens allowed, for example screen-sizes or numbers"));
    }
    let status = field(check, "status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !CHECK_STATUS.contains(&status) {
        errors.push(format!(
            "{label}. The status must be one of {}",
            CHECK_STATUS.join(", ")
        ));
    }
    if !present(field(check, "summary")) {
        errors.push(format!("{label}. The summary is missing. Write the result in numbers, or the reason when you skipped it"));
    }
    if !errors.is_empty() {
        return errors;
    }

    let summary = field(check, "summary")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if status == "skipped" {
        if summary.trim().encode_utf16().count() < 12 {
            errors.push(format!(
                "{label}. You skipped it, so the summary must say why, at least a short sentence"
            ));
        }
        return errors;
    }
    if !summary.chars().any(|c| c.is_ascii_digit()) {
        errors.push(format!("{label}. The summary has no numbers. Give counts with totals, for example \"0 broken of 212 elements across 15 viewports\""));
    }

    let kind = kind.and_then(Value::as_str).unwrap_or_default();
    let text = output_text(root, kind);
    let screen_runs: Vec<Value> = if kind == "screen-sizes" {
        matrices(root, global)
            .into_iter()
            .filter(|matrix| {
                matrix.get("matrix").and_then(Value::as_str) == Some("all-rotate")
                    && (matrix.get("startedAt").is_none_or(Value::is_null)
                        || after == 0
                        || started_millis(matrix).is_some_and(|millis| millis >= after))
            })
            .collect()
    } else {
        Vec::new()
    };
    let big_run: Vec<&Value> = screen_runs
        .iter()
        .filter(|matrix| {
            matrix.get("sealed").and_then(Value::as_bool) == Some(true)
                && target_is_ours(root, target(matrix), run)
                && target_matches_run(target(matrix), run)
        })
        .collect();
    if kind == "screen-sizes" && big_run.is_empty() {
        let elsewhere = screen_runs
            .iter()
            .find(|matrix| matrix.get("sealed").and_then(Value::as_bool) == Some(true));
        let reason = if elsewhere.is_some_and(|matrix| target_is_ours(root, target(matrix), run)) {
            format!(
                "but run.json says the app opens at {}",
                run.and_then(|run| run.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            )
        } else {
            "which is not this project".to_owned()
        };
        let typed = if let Some(elsewhere) = elsewhere {
            let target = elsewhere
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("no page");
            format!(" The all-rotate run in .100x/shots looked at {target}, {reason}.")
        } else if !screen_runs.is_empty() {
            " The all-rotate run in .100x/shots was not written by `100x shots`, or was changed after it was.".to_owned()
        } else {
            String::new()
        };
        errors.push(format!("{label}. It says {status} but no all-rotate screen run backs it up.{typed} Run `100x shots <url> --label must-not-break --matrix all-rotate --resize-test`. It measures every screen size and records the result itself, so no output file is needed."));
        return errors;
    }
    if kind != "screen-sizes"
        && text
            .as_deref()
            .is_none_or(|text| text.trim().encode_utf16().count() < 20)
    {
        errors.push(format!("{label}. It says {status} but there is no output to back it up. Save the check output to .100x/must-not-break/{kind}.txt, for example by ending the command with | tee .100x/must-not-break/{kind}.txt"));
        return errors;
    }
    if status == "pass" {
        let output = text.as_deref().unwrap_or_default();
        if let Some(count) = red_count()
            .captures_iter(output)
            .filter_map(|hit| hit.get(1))
            .filter_map(|count| count.as_str().parse::<u64>().ok())
            .find(|count| *count > 0)
        {
            errors.push(format!(
                "{label}. It says pass but .100x/must-not-break/{kind}.txt reports {count} failing"
            ));
        }
        if red_line().is_match(output) {
            errors.push(format!("{label}. It says pass but .100x/must-not-break/{kind}.txt has a FAIL line. Save the green run there and keep the red run in {kind}-red.txt"));
        }
        let newest = big_run
            .into_iter()
            .max_by_key(|matrix| started_millis(matrix).unwrap_or(0));
        let broken = newest
            .and_then(|matrix| matrix.get("totals"))
            .and_then(|totals| totals.get("broken"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if broken > 0 {
            let run_label = newest
                .and_then(|matrix| matrix.get("label"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            errors.push(format!("{label}. It says pass but the newest all-rotate screen run \"{run_label}\" has {broken} broken findings"));
        }
    }
    errors
}

/// The errors in the run's must-not-break checks, and the list they came from.
pub fn check_must_not_break<'a>(
    root: &Path,
    global: &Path,
    run: Option<&'a Value>,
    after: i64,
) -> (Vec<String>, Vec<&'a Value>) {
    let list = must_not_break_list(run);
    let mut errors = Vec::new();
    if list.is_empty() {
        return (
            vec!["No must-not-break check is recorded. Record it with 100x run push mustNotBreak. See the must-not-break mode of the 100x skill".to_owned()],
            list,
        );
    }
    if list.len() > MAX_CHECKS {
        errors.push(format!(
            "There are {} must-not-break checks. An app has one or two, never more",
            list.len()
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for check in &list {
        let kind = check.get("kind").and_then(Value::as_str);
        if !seen.insert(kind) {
            errors.push(format!(
                "The must-not-break check \"{}\" is listed twice",
                kind.unwrap_or("undefined")
            ));
        }
        errors.extend(check_one(root, global, check, after, run));
    }
    (errors, list)
}

/// Pass only when every check passed. Fail when any failed. Skipped otherwise.
pub fn must_not_break_outcome(run: Option<&Value>) -> &'static str {
    let list = must_not_break_list(run);
    if list.is_empty() {
        return "none";
    }
    if list
        .iter()
        .any(|check| check.get("status").and_then(Value::as_str) == Some("fail"))
    {
        return "fail";
    }
    if list
        .iter()
        .all(|check| check.get("status").and_then(Value::as_str) == Some("pass"))
    {
        "pass"
    } else {
        "skipped"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckWords {
    pub kind: String,
    pub outcome: String,
    pub sentence: String,
}

/// The kind in words ("screen sizes passed") for the morning page and the ranking.
pub fn check_words(check: &Value) -> CheckWords {
    let status = check.get("status").and_then(Value::as_str);
    let outcome = match status {
        Some("pass") => "passed".to_owned(),
        Some("fail") => "FAILED".to_owned(),
        Some("skipped") => "skipped".to_owned(),
        Some(other) if !other.trim().is_empty() => other.to_owned(),
        _ => "unknown".to_owned(),
    };
    let kind = check
        .get("kind")
        .and_then(Value::as_str)
        .filter(|kind| !kind.trim().is_empty())
        .map(|kind| kind.replace('-', " "))
        .unwrap_or_else(|| "check".to_owned());
    let mut chars = outcome.chars();
    let sentence = chars
        .next()
        .map(|head| head.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default();
    CheckWords {
        kind,
        outcome,
        sentence,
    }
}

/// One line naming every check and whether it passed.
pub fn must_not_break_line(run: Option<&Value>) -> String {
    let list = must_not_break_list(run);
    if list.is_empty() {
        return "none".to_owned();
    }
    list.iter()
        .map(|check| {
            let words = check_words(check);
            format!("{} {}", words.kind, words.outcome)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project() -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(temp.path().join(".100x")).expect("project");
        temp
    }

    fn write_matrix(temp: &tempfile::TempDir, label: &str, value: Value) {
        let dir = temp.path().join(".100x/shots").join(label);
        std::fs::create_dir_all(&dir).expect("shots");
        std::fs::write(dir.join("matrix.json"), value.to_string()).expect("matrix");
    }

    fn matrix(temp: &tempfile::TempDir, label: &str, extra: Value) {
        let broken = extra.get("broken").and_then(Value::as_u64).unwrap_or(0);
        let started_at = extra
            .get("startedAt")
            .cloned()
            .unwrap_or(json!("2026-01-01T00:00:00.000Z"));
        let kind = extra.get("matrix").cloned().unwrap_or(json!("all-rotate"));
        write_matrix(
            temp,
            label,
            json!({
                "tool": "100x shots",
                "target": "http://localhost:5173",
                "matrix": kind,
                "startedAt": started_at,
                "viewports": [{ "name": "a" }, { "name": "b" }],
                "summary": { "totals": { "broken": broken, "weak": 0, "info": 0 }, "byCheck": {}, "states": 3, "examined": 212 },
            }),
        );
    }

    fn check(kind: &str, status: &str, summary: &str) -> Value {
        json!({ "kind": kind, "status": status, "summary": summary })
    }

    #[test]
    fn a_run_with_no_check_is_refused() {
        let temp = project();
        let run = json!({ "url": "http://127.0.0.1:5999/" });
        let (errors, list) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(list.is_empty());
        assert_eq!(
            errors,
            vec![
                "No must-not-break check is recorded. Record it with 100x run push mustNotBreak. See the must-not-break mode of the 100x skill"
            ]
        );
    }

    #[test]
    fn three_checks_and_a_duplicate_are_refused() {
        let temp = project();
        let run = json!({ "mustNotBreak": [
            check("screen-sizes", "pass", "0 broken of 212"),
            check("numbers", "pass", "12 of 12 cases"),
            check("main-flow", "pass", "3 of 3 flows")
        ] });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors.iter().any(|error| error
                == "There are 3 must-not-break checks. An app has one or two, never more"),
            "{errors:#?}"
        );

        let run = json!({ "mustNotBreak": [
            check("numbers", "pass", "12 of 12 cases"),
            check("numbers", "pass", "12 of 12 cases")
        ] });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error == "The must-not-break check \"numbers\" is listed twice"),
            "{errors:#?}"
        );
    }

    #[test]
    fn a_missing_kind_and_an_empty_kind_are_different_checks() {
        let temp = project();
        let run = json!({ "mustNotBreak": [
            { "status": "pass", "summary": "12 of 12 cases" },
            { "kind": "", "status": "pass", "summary": "12 of 12 cases" }
        ] });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            !errors.iter().any(|error| error.contains("is listed twice")),
            "{errors:#?}"
        );

        let run = json!({ "mustNotBreak": [
            { "status": "pass", "summary": "12 of 12 cases" },
            { "status": "pass", "summary": "12 of 12 cases" }
        ] });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error == "The must-not-break check \"undefined\" is listed twice"),
            "{errors:#?}"
        );
    }

    #[test]
    fn a_bad_kind_status_or_summary_is_named() {
        let temp = project();
        let run = json!({ "mustNotBreak": [{ "kind": {}, "status": 0, "summary": 12 }] });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(errors.iter().any(|error| error == "the must-not-break check. The kind must be one lowercase word, hyphens allowed, for example screen-sizes or numbers"), "{errors:#?}");
        assert!(
            errors
                .iter()
                .any(|error| error.contains("The status must be one of pass, fail, skipped")),
            "{errors:#?}"
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("The summary is missing")),
            "{errors:#?}"
        );

        let run = json!({ "mustNotBreak": check("Money Math!", "pass", "12 of 12 cases") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("The kind must be one lowercase word")),
            "{errors:#?}"
        );

        let run = json!({ "mustNotBreak": check("numbers", "pass", "looks good") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("The summary has no numbers")),
            "{errors:#?}"
        );
    }

    #[test]
    fn a_skipped_check_needs_a_reason() {
        let temp = project();
        let run = json!({ "mustNotBreak": check("screen-sizes", "skipped", "later") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("You skipped it, so the summary must say why")),
            "{errors:#?}"
        );
        let run = json!({ "mustNotBreak": check("screen-sizes", "skipped", "the app has no screen at all") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn a_check_without_output_is_refused() {
        let temp = project();
        let run = json!({ "mustNotBreak": check("numbers", "pass", "12 of 12 cases") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(errors.iter().any(|error| error.contains("It says pass but there is no output to back it up. Save the check output to .100x/must-not-break/numbers.txt")), "{errors:#?}");
    }

    #[test]
    fn a_pass_its_output_contradicts_is_refused() {
        let temp = project();
        std::fs::create_dir_all(temp.path().join(".100x/must-not-break")).expect("folder");
        std::fs::write(
            temp.path().join(".100x/must-not-break/screen-sizes.txt"),
            "ok 10\nℹ pass 10\nℹ fail 2\n",
        )
        .expect("output");
        let run = json!({ "mustNotBreak": check("screen-sizes", "pass", "0 broken of 212") });
        std::fs::create_dir_all(temp.path().join(".100x/shots/final")).expect("shots");
        std::fs::write(
            temp.path().join(".100x/shots/final/matrix.json"),
            json!({ "target": "http://localhost:5173", "matrix": "all-rotate", "startedAt": "2026-01-01T00:00:00.000Z", "viewports": [], "summary": { "totals": { "broken": 0 } } }).to_string(),
        ).expect("matrix");
        crate::seal::seal_file(
            temp.path(),
            &temp.path().join(".100x/shots/final/matrix.json"),
        )
        .expect("seal");
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("reports 2 failing")),
            "{errors:#?}"
        );
    }

    #[test]
    fn a_pass_with_a_fail_line_is_refused() {
        let temp = project();
        std::fs::create_dir_all(temp.path().join(".100x/must-not-break")).expect("folder");
        std::fs::write(temp.path().join(".100x/must-not-break/screen-sizes.txt"), "pass  finite. 48 h of play\nFAIL  gaps. longest wait 60.5 min, limit 20\npass  offline. 0 error\n").expect("output");
        let run = json!({ "mustNotBreak": check("screen-sizes", "fail", "1 of 3 checks fail") });
        std::fs::create_dir_all(temp.path().join(".100x/shots/final")).expect("shots");
        std::fs::write(
            temp.path().join(".100x/shots/final/matrix.json"),
            json!({ "target": "http://localhost:5173", "matrix": "all-rotate", "startedAt": "2026-01-01T00:00:00.000Z", "viewports": [], "summary": { "totals": { "broken": 0 } } }).to_string(),
        ).expect("matrix");
        crate::seal::seal_file(
            temp.path(),
            &temp.path().join(".100x/shots/final/matrix.json"),
        )
        .expect("seal");
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors.is_empty(),
            "a fail status is not held to the pass wording: {errors:#?}"
        );
        let run = json!({ "mustNotBreak": check("screen-sizes", "pass", "0 broken of 212") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors.iter().any(|error| error.contains("has a FAIL line")),
            "{errors:#?}"
        );
    }

    #[test]
    fn a_fail_line_after_a_lone_break_is_found() {
        for text in [
            "ok\rFAIL  gaps",
            "ok\u{2028}FAIL  gaps",
            "ok\u{2029}FAIL  gaps",
        ] {
            assert!(red_line().is_match(text), "{text:?}");
        }
        for text in ["ok\rℹ fail 2", "ok\u{2028}ℹ fail 2", "ok\u{2029}ℹ fail 2"] {
            assert!(red_count().captures(text).is_some(), "{text:?}");
        }
    }

    #[test]
    fn screen_sizes_need_an_all_rotate_run_signed_after_the_run_started() {
        let temp = project();
        let run = json!({ "mustNotBreak": check("screen-sizes", "pass", "0 broken of 212") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("no all-rotate screen run backs it up")),
            "{errors:#?}"
        );
        assert!(
            errors.iter().any(|error| error.contains(
                "Run `100x shots <url> --label must-not-break --matrix all-rotate --resize-test`"
            )),
            "{errors:#?}"
        );

        matrix(&temp, "must-not-break", json!({}));
        let file = temp.path().join(".100x/shots/must-not-break/matrix.json");
        crate::seal::seal_file(temp.path(), &file).expect("seal");
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(errors.is_empty(), "{errors:#?}");

        let after = chrono::DateTime::parse_from_rfc3339("2026-01-02T00:00:00.000Z")
            .expect("date")
            .timestamp_millis();
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), after);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("no all-rotate screen run backs it up")),
            "a run from before the start does not count: {errors:#?}"
        );
    }

    #[test]
    fn a_newest_run_with_broken_findings_contradicts_a_pass() {
        let temp = project();
        let run = json!({ "mustNotBreak": check("screen-sizes", "pass", "0 broken of 212") });
        matrix(&temp, "must-not-break", json!({ "broken": 4 }));
        let file = temp.path().join(".100x/shots/must-not-break/matrix.json");
        crate::seal::seal_file(temp.path(), &file).expect("seal");
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors.iter().any(|error| error.contains(
                "the newest all-rotate screen run \"must-not-break\" has 4 broken findings"
            )),
            "{errors:#?}"
        );
    }

    #[test]
    fn a_run_of_someone_elses_site_does_not_back_a_pass() {
        let temp = project();
        let run = json!({ "mustNotBreak": check("screen-sizes", "pass", "0 broken of 212") });
        write_matrix(
            &temp,
            "must-not-break",
            json!({ "target": "https://example.com/", "matrix": "all-rotate", "startedAt": "2026-01-01T00:00:00.000Z", "viewports": [], "summary": { "totals": { "broken": 0 } } }),
        );
        let file = temp.path().join(".100x/shots/must-not-break/matrix.json");
        crate::seal::seal_file(temp.path(), &file).expect("seal");
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("which is not this project")),
            "{errors:#?}"
        );
    }

    #[test]
    fn outcome_ranks_fail_over_skipped_over_pass() {
        assert_eq!(must_not_break_outcome(None), "none");
        assert_eq!(
            must_not_break_outcome(Some(&json!({ "mustNotBreak": [] }))),
            "none"
        );
        assert_eq!(
            must_not_break_outcome(Some(
                &json!({ "mustNotBreak": check("a", "pass", "1 of 1") })
            )),
            "pass"
        );
        assert_eq!(
            must_not_break_outcome(Some(
                &json!({ "mustNotBreak": check("a", "skipped", "why") })
            )),
            "skipped"
        );
        assert_eq!(
            must_not_break_outcome(Some(
                &json!({ "mustNotBreak": [check("a", "pass", "1 of 1"), check("b", "fail", "1 of 2")] })
            )),
            "fail"
        );
    }

    #[test]
    fn words_and_line_name_the_kind_and_outcome() {
        assert_eq!(
            check_words(&check("screen-sizes", "pass", "0 broken")),
            CheckWords {
                kind: "screen sizes".to_owned(),
                outcome: "passed".to_owned(),
                sentence: "Passed".to_owned()
            }
        );
        assert_eq!(
            check_words(&check("numbers", "fail", "1 of 2")),
            CheckWords {
                kind: "numbers".to_owned(),
                outcome: "FAILED".to_owned(),
                sentence: "FAILED".to_owned()
            }
        );
        assert_eq!(
            check_words(&json!({})),
            CheckWords {
                kind: "check".to_owned(),
                outcome: "unknown".to_owned(),
                sentence: "Unknown".to_owned()
            }
        );
        assert_eq!(must_not_break_line(None), "none");
        assert_eq!(
            must_not_break_line(Some(
                &json!({ "mustNotBreak": [check("screen-sizes", "pass", "0"), check("game-economy", "fail", "1")] })
            )),
            "screen sizes passed, game economy FAILED"
        );
    }

    #[test]
    fn an_output_file_with_a_bad_byte_still_backs_the_check() {
        let temp = project();
        std::fs::create_dir_all(temp.path().join(".100x/must-not-break")).expect("folder");
        let mut output = b"0 broken of 212 elements\n".to_vec();
        output.push(0xff);
        std::fs::write(temp.path().join(".100x/must-not-break/numbers.txt"), output)
            .expect("output");
        let run = json!({ "mustNotBreak": check("numbers", "pass", "0 broken of 212") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn a_skipped_reason_is_counted_in_characters() {
        let temp = project();
        let run = json!({ "mustNotBreak": check("screen-sizes", "skipped", "não há tela") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("You skipped it, so the summary must say why")),
            "{errors:#?}"
        );
    }

    #[test]
    fn output_text_is_counted_in_characters() {
        let temp = project();
        std::fs::create_dir_all(temp.path().join(".100x/must-not-break")).expect("folder");
        std::fs::write(
            temp.path().join(".100x/must-not-break/numbers.txt"),
            "héllo wörld 1234567",
        )
        .expect("output");
        let run = json!({ "mustNotBreak": check("numbers", "pass", "12 of 12 cases") });
        let (errors, _) = check_must_not_break(temp.path(), temp.path(), Some(&run), 0);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("there is no output to back it up")),
            "{errors:#?}"
        );
    }
}
