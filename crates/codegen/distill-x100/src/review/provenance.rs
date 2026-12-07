// Modified for Distill by Samuel Fajreldines, 2026.
//! Which model ran a helper, read from Distill's own `.100x/helpers.jsonl` (upstream `lib/provenance.mjs`).

use std::fs;
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

use crate::project;
use crate::review::models::same_model;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperStart {
    pub at: Option<String>,
    pub id: String,
    pub model: Option<String>,
    pub kind: Option<String>,
    pub task: String,
    pub builder: Option<String>,
}

fn string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The helpers recorded since `hours` ago, oldest first. Only Distill's own lines are read.
pub fn recent_helpers(root: &Path, hours: f64, now: DateTime<Utc>) -> Vec<HelperStart> {
    let Ok(bytes) = fs::read(project::state_file(root, &["helpers.jsonl"])) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let cutoff = chrono::Duration::try_milliseconds((hours * 3_600_000.0) as i64)
        .and_then(|span| now.checked_sub_signed(span))
        .unwrap_or(DateTime::<Utc>::MIN_UTC);
    let mut helpers: Vec<HelperStart> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let row = serde_json::from_str::<Value>(line).ok()?;
            if !row.is_object() || row.get("source").and_then(Value::as_str) != Some("distill") {
                return None;
            }
            let at = string(row.get("at"));
            if let Some(at) = at.as_deref()
                && let Ok(at) = DateTime::parse_from_rfc3339(at)
                && at < cutoff
            {
                return None;
            }
            Some(HelperStart {
                at,
                id: string(row.get("agentId")).unwrap_or_default(),
                model: string(row.get("model")),
                kind: string(row.get("type")),
                task: row
                    .get("task")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                builder: string(row.get("builder")),
            })
        })
        .collect();
    helpers.sort_by(|a, b| a.at.cmp(&b.at));
    helpers
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verify {
    pub status: String,
    pub requested: String,
    pub ran: Option<String>,
    pub id: Option<String>,
    pub started_at: Option<String>,
    pub why: Option<String>,
    pub self_review: bool,
}

/// `ok` when the model that ran is the one asked for, `mismatch` when another ran, `unknown` when the record cannot say.
pub fn verify_helper(helpers: &[HelperStart], requested: &str, task_has: Option<&str>) -> Verify {
    let matching: Vec<&HelperStart> = helpers
        .iter()
        .filter(|helper| helper.kind.as_deref() == Some("x100-judge"))
        .filter(|helper| task_has.is_none_or(|text| helper.task.contains(text)))
        .collect();
    let Some(helper) = matching.last() else {
        let why = if helpers.is_empty() {
            "the record holds no helper start".to_owned()
        } else {
            format!(
                "{} helpers are in the record and none was started with {}",
                helpers.len(),
                task_has.map_or_else(
                    || "a task".to_owned(),
                    |text| format!("a task that names {text}")
                )
            )
        };
        return Verify {
            status: "unknown".to_owned(),
            requested: requested.to_owned(),
            ran: None,
            id: None,
            started_at: None,
            why: Some(why),
            self_review: false,
        };
    };
    let ran = helper.model.clone();
    let status = match ran.as_deref() {
        Some(model) if same_model(model, requested) => "ok",
        Some(_) => "mismatch",
        None => "unknown",
    };
    Verify {
        status: status.to_owned(),
        requested: requested.to_owned(),
        ran: ran.clone(),
        id: (!helper.id.is_empty()).then(|| helper.id.clone()),
        started_at: helper.at.clone(),
        why: (status == "unknown").then(|| "the record names no model for that helper".to_owned()),
        self_review: ran.is_some() && ran == helper.builder,
    }
}

/// "model x6, other x2", the most used first.
pub fn tally(helpers: &[HelperStart]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for helper in helpers {
        let model = helper
            .model
            .clone()
            .unwrap_or_else(|| "no model named".to_owned());
        match counts.iter_mut().find(|(name, _)| name == &model) {
            Some((_, runs)) => *runs += 1,
            None => counts.push((model, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts
        .into_iter()
        .map(|(model, runs)| format!("{model} x{runs}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn iso(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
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

    fn row(at: &str, model: &str, task: &str) -> Value {
        json!({
            "at": at,
            "agentId": "a1",
            "type": "x100-judge",
            "model": model,
            "requested": model,
            "builder": "builder-model",
            "task": task,
            "status": "finished",
            "seconds": 12,
            "source": "distill"
        })
    }

    #[test]
    fn only_distill_lines_are_read_and_the_latest_matching_task_wins() {
        let temp = project(&[
            row("2026-11-21T10:00:00.000Z", "first", "judge /project"),
            row("2026-11-21T10:05:00.000Z", "second", "judge /project"),
            json!({"at": "2026-11-21T10:06:00.000Z", "type": "other", "model": "not-a-judge", "task": "judge /project", "source": "distill"}),
            json!({"at": "2026-11-21T10:07:00.000Z", "model": "upstream", "task": "judge /project"}),
        ]);
        let now = DateTime::parse_from_rfc3339("2026-11-21T11:00:00Z")
            .expect("date")
            .with_timezone(&Utc);
        let helpers = recent_helpers(temp.path(), 24.0, now);
        assert_eq!(helpers.len(), 3);
        let result = verify_helper(&helpers, "second", Some("/project"));
        assert_eq!(result.status, "ok");
        assert_eq!(result.ran.as_deref(), Some("second"));
        assert_eq!(
            verify_helper(&helpers, "other", Some("/project")).status,
            "mismatch"
        );
        assert_eq!(
            verify_helper(&helpers, "second", Some("elsewhere")).status,
            "unknown"
        );
    }

    #[test]
    fn a_byte_that_is_not_utf8_does_not_hide_the_helpers_before_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(temp.path().join(".100x")).expect("state");
        fs::write(
            temp.path().join(".100x/helpers.jsonl"),
            b"{\"at\":\"2026-11-21T10:00:00.000Z\",\"agentId\":\"a1\",\"type\":\"x100-judge\",\"model\":\"m\",\"task\":\"judge\",\"source\":\"distill\"}\n\xff\n",
        )
        .expect("ledger");
        let now = DateTime::parse_from_rfc3339("2026-11-21T11:00:00Z")
            .expect("date")
            .with_timezone(&Utc);
        let helpers = recent_helpers(temp.path(), 24.0, now);
        assert_eq!(helpers.len(), 1);
        assert_eq!(helpers[0].model.as_deref(), Some("m"));
    }

    #[test]
    fn a_helper_that_ran_the_builders_model_is_a_self_review() {
        let temp = project(&[row(
            "2026-11-21T10:00:00.000Z",
            "builder-model",
            "judge /project",
        )]);
        let now = DateTime::parse_from_rfc3339("2026-11-21T11:00:00Z")
            .expect("date")
            .with_timezone(&Utc);
        let helpers = recent_helpers(temp.path(), 24.0, now);
        assert!(verify_helper(&helpers, "builder-model", None).self_review);
        assert_eq!(tally(&helpers), "builder-model x1");
    }
}
