// Modified for Distill by Samuel Fajreldines, 2026.
//! What the helpers of one run cost (upstream `lib/spend.mjs`).
//!
//! Reads `.100x/helpers.jsonl` in both formats: the upstream row and Distill's row with `source: "distill"`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use chrono::DateTime;
use serde_json::Value;

use crate::eval::words::to_fixed;
use crate::{Fail, config, project, words};

fn rows(root: &Path) -> Vec<Value> {
    let Ok(bytes) = fs::read(project::state_file(root, &["helpers.jsonl"])) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    text.split('\n')
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(Value::is_object)
        })
        .collect()
}

fn at_ms(row: &Value) -> Option<i64> {
    row.get("at")
        .and_then(Value::as_str)
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp_millis())
}

fn number(row: &Value, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spent {
    pub runs: usize,
    pub tokens: f64,
    pub seconds: f64,
    pub unreported: usize,
}

/// Totals over every helper the run has started.
pub fn spent_ledger(root: &Path) -> Spent {
    let all = rows(root);
    Spent {
        runs: all.len(),
        tokens: all.iter().map(|row| number(row, "tokens")).sum(),
        seconds: all.iter().map(|row| number(row, "seconds")).sum(),
        unreported: all
            .iter()
            .filter(|row| row.get("tokens").is_some_and(Value::is_null))
            .count(),
    }
}

/// The helpers started since `since_ms`. A row with no readable time counts.
pub fn helper_runs_since(root: &Path, since_ms: Option<i64>) -> usize {
    rows(root)
        .iter()
        .filter(|row| match at_ms(row) {
            None => true,
            Some(at) => since_ms.is_none_or(|since| at >= since),
        })
        .count()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRuns {
    pub model: String,
    pub runs: usize,
}

/// The helpers started since `since_ms`, counted by the model they ran.
pub fn helper_models_since(root: &Path, since_ms: i64) -> Vec<ModelRuns> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for row in rows(root) {
        if at_ms(&row).is_some_and(|at| at < since_ms) {
            continue;
        }
        let model = row
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .unwrap_or("unnamed model");
        *counts.entry(model.to_owned()).or_default() += 1;
    }
    let mut list: Vec<ModelRuns> = counts
        .into_iter()
        .map(|(model, runs)| ModelRuns { model, runs })
        .collect();
    list.sort_by(|a, b| b.runs.cmp(&a.runs));
    list
}

/// `budget.tokens`, or `None` when no cap is set.
pub fn budget_of(root: &Path, global: &Path) -> Result<Option<i64>, Fail> {
    let loaded = config::load(root, global)?;
    let cap = loaded
        .effective
        .get("budget")
        .and_then(|budget| budget.get("tokens"));
    Ok(match cap {
        None | Some(Value::Null) => None,
        Some(value) => value
            .as_i64()
            .or_else(|| value.as_f64().map(|value| value as i64)),
    })
}

fn digits(tokens: f64) -> String {
    let sign = if tokens.is_sign_negative() { "-" } else { "" };
    let text = format!("{:.3}", tokens.abs());
    let text = text.trim_end_matches('0').trim_end_matches('.');
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut digits = String::new();
    for (at, ch) in whole.chars().enumerate() {
        if at > 0 && (whole.len() - at).is_multiple_of(3) {
            digits.push(',');
        }
        digits.push(ch);
    }
    if fraction.is_empty() {
        format!("{sign}{digits}")
    } else {
        format!("{sign}{digits}.{fraction}")
    }
}

fn grouped(tokens: f64) -> String {
    if tokens >= 1e6 {
        return format!("{}M", to_fixed(tokens / 1e6, 1));
    }
    digits(tokens)
}

fn time(seconds: f64) -> String {
    if seconds < 5400.0 {
        words::plural((seconds / 60.0).round() as usize, "minute")
    } else {
        format!("{} hours", to_fixed(seconds / 3600.0, 1))
    }
}

/// One line for `status` and the end of a helper run. Empty when no helper has run and no cap is set.
pub fn spend_line(root: &Path, global: &Path) -> Result<Option<String>, Fail> {
    let total = spent_ledger(root);
    let cap = budget_of(root, global)?;
    if total.runs == 0 && cap.is_none() {
        return Ok(None);
    }
    let unreported = if total.unreported > 0 {
        format!(
            ", and {} reported no token count, so the total is a floor",
            words::plural(total.unreported, "helper")
        )
    } else {
        String::new()
    };
    let left = match cap {
        None => String::new(),
        Some(cap) => format!(
            " Cap {} tokens (budget.tokens), {}.",
            grouped(cap as f64),
            if total.tokens >= cap as f64 {
                "spent".to_owned()
            } else {
                format!("{} left", grouped((cap as f64 - total.tokens).max(0.0)))
            }
        ),
    };
    Ok(Some(format!(
        "{}, {} tokens, {} of helper time{unreported}.{left}",
        words::plural(total.runs, "helper run"),
        grouped(total.tokens),
        time(total.seconds)
    )))
}

/// Checked before a helper starts. A cap is a stop, and it is lifted by raising the setting.
pub fn refuse_when_spent(root: &Path, global: &Path) -> Result<(), Fail> {
    let Some(cap) = budget_of(root, global)? else {
        return Ok(());
    };
    let total = spent_ledger(root);
    if total.tokens >= cap as f64 {
        return Err(Fail::new(format!(
            "The budget is spent: this run's helpers have used {} tokens and budget.tokens is {}. No helper starts. Raise it with `100x config set budget.tokens <number> --local`, or take the cap off with `100x config unset budget.tokens --local`.",
            digits(total.tokens),
            digits(cap as f64)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(rows: &[Value]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(temp.path().join(".100x")).expect("state");
        let text = rows
            .iter()
            .map(|row| row.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(temp.path().join(".100x/helpers.jsonl"), format!("{text}\n")).expect("ledger");
        temp
    }

    #[test]
    fn a_byte_that_is_not_utf8_does_not_hide_the_rows_before_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(temp.path().join(".100x")).expect("state");
        fs::write(
            temp.path().join(".100x/helpers.jsonl"),
            b"{\"at\":\"2026-11-21T10:00:00Z\",\"model\":\"alpha\",\"tokens\":10,\"seconds\":60}\n\xff\n",
        )
        .expect("ledger");
        let total = spent_ledger(temp.path());
        assert_eq!(total.runs, 1);
        assert_eq!(total.tokens, 10.0);
    }

    #[test]
    fn a_row_at_the_start_counts_and_one_before_it_does_not() {
        let temp = project(&[
            json!({"at": "2026-11-21T10:00:00Z", "model": "alpha", "tokens": 10, "seconds": 60}),
            json!({"at": "2026-11-21T10:05:00Z", "model": "alpha", "tokens": 20, "seconds": 120}),
            json!({"at": "not a time", "model": "beta", "tokens": null, "seconds": 30}),
        ]);
        let start = DateTime::parse_from_rfc3339("2026-11-21T10:00:00Z")
            .expect("date")
            .timestamp_millis();
        assert_eq!(helper_runs_since(temp.path(), Some(start)), 3);
        assert_eq!(helper_runs_since(temp.path(), Some(start + 301_000)), 1);
        assert_eq!(
            helper_models_since(temp.path(), start),
            vec![
                ModelRuns {
                    model: "alpha".to_owned(),
                    runs: 2
                },
                ModelRuns {
                    model: "beta".to_owned(),
                    runs: 1
                },
            ]
        );
        let total = spent_ledger(temp.path());
        assert_eq!(total.runs, 3);
        assert_eq!(total.tokens, 30.0);
        assert_eq!(total.unreported, 1);
    }

    #[test]
    fn distill_rows_count_like_upstream_rows() {
        let temp = project(&[json!({
            "at": "2026-11-21T10:00:00Z",
            "agentId": "a",
            "type": "x100-judge",
            "model": "judge",
            "requested": "judge",
            "builder": "builder",
            "task": "judge",
            "status": "finished",
            "seconds": 12,
            "source": "distill"
        })]);
        assert_eq!(helper_runs_since(temp.path(), None), 1);
    }

    #[test]
    fn half_way_counts_round_up_like_to_fixed() {
        let temp = project(&[json!({
            "at": "2026-11-21T10:00:00Z",
            "model": "alpha",
            "tokens": 1_250_000,
            "seconds": 8100
        })]);
        let line = spend_line(temp.path(), temp.path())
            .expect("line")
            .expect("spend line");
        assert!(line.contains("1.3M tokens"), "{line}");
        assert!(line.contains("2.3 hours"), "{line}");
    }

    #[test]
    fn a_spent_budget_names_both_counts_in_full_digits_not_millions() {
        let temp = project(&[json!({
            "at": "2026-11-21T10:00:00Z",
            "model": "alpha",
            "tokens": 2_100_000,
            "seconds": 60
        })]);
        fs::write(
            temp.path().join(".100x/config.json"),
            r#"{"budget":{"tokens":2100000}}"#,
        )
        .expect("config");
        let error = refuse_when_spent(temp.path(), temp.path()).expect_err("spent");
        assert!(
            error
                .message
                .contains("used 2,100,000 tokens and budget.tokens is 2,100,000"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_fractional_total_keeps_the_fraction_and_only_a_null_token_count_is_unreported() {
        let temp = project(&[
            json!({"at": "2026-11-21T10:00:00Z", "model": "alpha", "tokens": 1234.5, "seconds": 60}),
            json!({"at": "2026-11-21T10:01:00Z", "model": "alpha", "seconds": 30}),
            json!({"at": "2026-11-21T10:02:00Z", "model": "alpha", "tokens": null, "seconds": 1}),
        ]);
        let total = spent_ledger(temp.path());
        assert_eq!(total.unreported, 1);
        let line = spend_line(temp.path(), temp.path())
            .expect("line")
            .expect("spend line");
        assert!(line.contains("1,234.5 tokens"), "{line}");
        assert!(line.contains("1 helper reported no token count"), "{line}");
    }
}
