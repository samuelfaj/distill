// Modified for Distill by Samuel Fajreldines, 2026.
//! Where a run stands (upstream `lib/status.mjs` and `lib/commands/status.mjs`).

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::project::{finished_marker, read_asks, read_run, run_rows, started_at, state_file};
use crate::review::core::check_triage;
use crate::review::rounds::{findings_file, grind_verdict, grind_words, planned_for, read_state};
use crate::review::spend::spend_line;
use crate::runlog::clock::{clock_status, clock_time, describe};
use crate::runlog::decisions::COLUMNS;
use crate::runlog::runfile::modern;
use crate::words::verdict_say;
use crate::{CmdResult, Ctx, Fail, config, git, paths};

const EARLIER: &str = "100x/archive/";

fn read_text(file: &Path) -> String {
    fs::read(file)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn read_json(file: &Path) -> Option<Value> {
    serde_json::from_str(&read_text(file)).ok()
}

fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn started(root: &Path) -> Option<String> {
    started_at(root)
}

fn stage_tags(root: &Path) -> Vec<String> {
    git::git(root, &["tag", "-l", "100x/*"])
        .map(|out| {
            out.split('\n')
                .filter(|tag| !tag.is_empty())
                .filter(|tag| !tag.starts_with(EARLIER))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn judging(root: &Path, global: &Path) -> Option<Value> {
    let state = read_state(root);
    if state.entries.is_empty() {
        return None;
    }
    let review = config::load(root, global)
        .ok()
        .and_then(|loaded| loaded.effective.get("review").cloned())
        .unwrap_or_else(|| json!({}));
    let last = state.entries.last().expect("entries is not empty");
    let last_slot = last.get("slot").and_then(Value::as_i64).unwrap_or(0);
    let grind_on = review.get("grind").and_then(Value::as_bool) == Some(true);
    let mut out = Map::new();
    out.insert("held".to_owned(), json!(state.entries.len()));
    out.insert(
        "planned".to_owned(),
        json!(planned_for(&state.entries, &review).max(last_slot)),
    );
    out.insert(
        "lastReady".to_owned(),
        last.get("ready").cloned().unwrap_or(Value::Null),
    );
    out.insert("grind".to_owned(), Value::Bool(grind_on));
    out.insert(
        "words".to_owned(),
        if grind_on {
            grind_words(&grind_verdict(&state.entries))
                .map(Value::String)
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    Some(Value::Object(out))
}

fn mtime_ms(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0)
}

fn iso_millis(ms: f64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms as i64)
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_owned())
}

fn state_line(state: &str, label: &str) -> Option<String> {
    let pattern = format!(r"(?im)^{}:\s*(.+)$", regex::escape(label));
    Regex::new(&pattern)
        .ok()?
        .captures(state)
        .and_then(|hit| hit.get(1))
        .map(|text| text.as_str().trim().to_owned())
}

fn parse_ms(text: &str) -> Option<f64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.timestamp_millis() as f64)
}

fn row_value(row: &crate::tsv::Row) -> Value {
    let mut object = Map::new();
    for column in COLUMNS {
        object.insert(
            column.to_owned(),
            Value::String(row.get(column).cloned().unwrap_or_default()),
        );
    }
    Value::Object(object)
}

/// Where the run in `root` stands, as the JSON `status --json` prints.
pub fn project_status(root: &Path, global: &Path, now: DateTime<Utc>) -> Value {
    let state = read_text(&state_file(root, &["STATE.md"]));
    let line = |label: &str| state_line(&state, label);
    let run = read_run(root).unwrap_or(Value::Null);
    let marker = finished_marker(root);
    let finished = marker.is_some();
    let half_finished = !finished
        && run
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
        && run.get("startedAt").and_then(Value::as_str) == started(root).as_deref()
        && {
            let id = run.get("id").and_then(Value::as_str).unwrap_or("");
            crate::gallery::registry::read_registry(global)
                .iter()
                .any(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        };
    let asks = read_asks(root);
    let asks_list = asks
        .get("asks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ask_count = |status: &str| {
        asks_list
            .iter()
            .filter(|ask| ask.get("status").and_then(Value::as_str) == Some(status))
            .count()
    };
    let rows = run_rows(root);
    let dirty = git::git(root, &["status", "--porcelain"]);
    let touched = ["STATE.md", "decisions.tsv", "project.md", "run.json"]
        .map(|name| mtime_ms(&state_file(root, &[name])));
    let state_at = touched[0];
    let last_at = rows
        .last()
        .and_then(|row| row.get("ts"))
        .and_then(|ts| parse_ms(ts))
        .unwrap_or(0.0);
    let mut out = Map::new();
    out.insert(
        "name".to_owned(),
        Value::String(
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
    );
    out.insert(
        "root".to_owned(),
        Value::String(root.to_string_lossy().into_owned()),
    );
    out.insert(
        "stateBehindMinutes".to_owned(),
        json!(if state_at > 0.0 && last_at > state_at {
            js_round((last_at - state_at) / 60_000.0) as i64
        } else {
            0
        }),
    );
    out.insert("stage".to_owned(), option_text(line("Stage")));
    out.insert("next".to_owned(), option_text(line("Next")));
    out.insert("risks".to_owned(), option_text(line("Open risks")));
    out.insert(
        "asks".to_owned(),
        json!({
            "total": asks_list.len(),
            "open": ask_count("open"),
            "dropped": ask_count("dropped")
        }),
    );
    out.insert(
        "decisions".to_owned(),
        json!({
            "count": rows.len(),
            "last": rows.last().map(row_value)
        }),
    );
    out.insert(
        "git".to_owned(),
        json!({
            "branch": git::git(root, &["symbolic-ref", "--short", "-q", "HEAD"]),
            "dirty": dirty
                .filter(|text| !text.is_empty())
                .map(|text| text.split('\n').count())
                .unwrap_or(0),
            "last": git::git(root, &["log", "-1", "--pretty=format:%h %s"]),
            "tags": stage_tags(root)
        }),
    );
    out.insert(
        "review".to_owned(),
        if findings_file(root).exists() {
            check_triage(root)
                .summary
                .and_then(|summary| serde_json::to_value(summary).ok())
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    out.insert(
        "rounds".to_owned(),
        judging(root, global).unwrap_or(Value::Null),
    );
    out.insert(
        "spend".to_owned(),
        spend_line(root, global)
            .ok()
            .flatten()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    out.insert("finished".to_owned(), Value::Bool(finished));
    out.insert("halfFinished".to_owned(), Value::Bool(half_finished));
    out.insert(
        "verdict".to_owned(),
        if finished {
            marker
                .as_ref()
                .and_then(|marker| marker.get("verdict"))
                .and_then(|verdict| {
                    modern(&json!({ "verdict": verdict }))
                        .get("verdict")
                        .cloned()
                })
                .or_else(|| run.get("verdict").cloned())
                .unwrap_or(Value::Null)
        } else {
            run.get("verdict").cloned().unwrap_or(Value::Null)
        },
    );
    out.insert(
        "finishedAt".to_owned(),
        if finished {
            marker
                .as_ref()
                .and_then(|marker| marker.get("finishedAt"))
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    let watchdog_file = state_file(root, &["watchdog.json"]);
    let watchdog = read_json(&watchdog_file);
    out.insert(
        "watchdog".to_owned(),
        watchdog.clone().unwrap_or(Value::Null),
    );
    out.insert(
        "watchdogDamaged".to_owned(),
        Value::Bool(
            watchdog_file.exists()
                && !watchdog
                    .as_ref()
                    .and_then(|watchdog| watchdog.get("scheduledTaskId"))
                    .is_some_and(truthy),
        ),
    );
    out.insert("clock".to_owned(), clock_status(root, now));
    out.insert("startedAt".to_owned(), option_text(started(root)));
    out.insert(
        "updatedAt".to_owned(),
        Value::String(iso_millis(
            touched.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        )),
    );
    Value::Object(out)
}

fn option_text(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Null)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn number(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// `3 minutes ago`, `2 hours ago`, `just now` or `unknown`.
pub fn ago(iso: &str, now_ms: i64) -> String {
    let Some(at) = parse_ms(iso) else {
        return "unknown".to_owned();
    };
    let minutes = js_round((now_ms as f64 - at) / 60_000.0) as i64;
    if minutes < 1 {
        "just now".to_owned()
    } else if minutes < 90 {
        format!("{minutes} minutes ago")
    } else {
        format!("{} hours ago", js_round(minutes as f64 / 60.0) as i64)
    }
}

pub const STATE_LINE_MAX: usize = 200;
pub const STALE_STATE_MINUTES: i64 = 30;

fn clip(text: &str) -> String {
    if text.chars().count() > STATE_LINE_MAX {
        let cut: String = text.chars().take(STATE_LINE_MAX - 1).collect();
        format!("{}… (all of it is in .100x/STATE.md)", cut.trim_end())
    } else {
        text.to_owned()
    }
}

/// The terminal form of [`project_status`].
pub fn format_status(status: &Value, now_ms: i64) -> String {
    let label = |name: &str, value: &str| format!("{name:<10} {value}");
    let mut lines = vec![format!(
        "{}  {}",
        text(status, "name").unwrap_or(""),
        text(status, "root").unwrap_or("")
    )];
    lines.push(label(
        "Stage",
        &clip(text(status, "stage").unwrap_or("not recorded in STATE.md")),
    ));
    let finished = status.get("finished").and_then(Value::as_bool) == Some(true);
    if !finished {
        lines.push(label(
            "Next",
            &clip(text(status, "next").unwrap_or("not recorded in STATE.md")),
        ));
        let behind = number(status, "stateBehindMinutes");
        if behind > STALE_STATE_MINUTES {
            lines.push(label(
                "State",
                &format!("STATE.md is {behind} minutes older than the last decision, so Stage and Next may be behind. Read `100x log --tail 8` before you trust them."),
            ));
        }
    }
    if let Some(risks) = text(status, "risks")
        && !risks.is_empty()
        && !Regex::new(r"(?i)^none")
            .expect("valid none regex")
            .is_match(risks)
    {
        lines.push(label("Risks", &clip(risks)));
    }
    let asks = status.get("asks").cloned().unwrap_or(Value::Null);
    let total = number(&asks, "total");
    lines.push(label(
        "Asks",
        &if total > 0 {
            format!(
                "{} of {total} closed, {} open",
                total - number(&asks, "open"),
                number(&asks, "open")
            )
        } else {
            "no ledger yet".to_owned()
        },
    ));
    let decisions = status.get("decisions").cloned().unwrap_or(Value::Null);
    let count = number(&decisions, "count");
    if count > 0 {
        let last = decisions.get("last").cloned().unwrap_or(Value::Null);
        let decision: String = text(&last, "decision")
            .unwrap_or("")
            .chars()
            .take(90)
            .collect();
        lines.push(label(
            "Decisions",
            &format!(
                "{count}. Last, {}. {decision}",
                text(&last, "phase").unwrap_or("")
            ),
        ));
    } else {
        lines.push(label("Decisions", "none yet"));
    }
    let git = status.get("git").cloned().unwrap_or(Value::Null);
    match text(&git, "branch") {
        Some(branch) => lines.push(label(
            "Git",
            &format!(
                "{branch}, {} uncommitted. Last {}",
                number(&git, "dirty"),
                text(&git, "last").unwrap_or("no commits")
            ),
        )),
        None => lines.push(label("Git", "not a git repository")),
    }
    if let Some(clock) = status.get("clock")
        && text(clock, "state") != Some("none")
        && !finished
    {
        lines.push(label("Clock", &describe(clock)));
    }
    if let Some(rounds) = status.get("rounds").filter(|value| !value.is_null()) {
        let said = match rounds.get("lastReady") {
            Some(Value::Null) => "gave no answer on whether it is ready to ship",
            Some(Value::Bool(true)) => "said ready to ship",
            _ => "said NOT ready to ship",
        };
        let grind = if rounds.get("grind").and_then(Value::as_bool) == Some(true) {
            format!(
                " Grind on. {}",
                rounds
                    .get("words")
                    .and_then(Value::as_str)
                    .unwrap_or("Not green yet.")
            )
        } else {
            String::new()
        };
        lines.push(label(
            "Rounds",
            &format!(
                "{} held of {} planned. The last judge {said}.{grind}",
                number(rounds, "held"),
                number(rounds, "planned")
            ),
        ));
    }
    if let Some(spend) = text(status, "spend") {
        lines.push(label("Spend", spend));
    }
    if let Some(review) = status.get("review").filter(|value| !value.is_null()) {
        lines.push(label(
            "Review",
            &format!(
                "{} findings, {} untriaged",
                number(review, "flags"),
                number(review, "untriaged")
            ),
        ));
    }
    if finished {
        let verdict = text(status, "verdict").unwrap_or("");
        lines.push(label(
            "Run",
            &format!(
                "FINISHED {}. Verdict {}. Call `100x-report` to see it with the rest.",
                ago(text(status, "finishedAt").unwrap_or(""), now_ms),
                verdict_say(verdict)
            ),
        ));
    } else if status.get("halfFinished").and_then(Value::as_bool) == Some(true) {
        lines.push(label(
            "Run",
            "NOT FINISHED. A finish stopped partway: the report page lists this run, and it has no finished marker. Run `100x finish` again.",
        ));
    } else {
        lines.push(label("Run", "NOT FINISHED"));
    }
    let watchdog = status.get("watchdog").cloned().unwrap_or(Value::Null);
    let task = watchdog.get("scheduledTaskId").and_then(|id| match id {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => (number.as_f64() != Some(0.0)).then(|| number.to_string()),
        Value::Bool(true) => Some("true".to_owned()),
        _ => None,
    });
    if let Some(id) = task {
        let ends_at = text(&watchdog, "endsAt");
        let ends = match ends_at.and_then(parse_ms) {
            None => String::new(),
            Some(ms) => format!(
                ", ends {} ({})",
                DateTime::<Utc>::from_timestamp_millis(ms as i64)
                    .map(clock_time)
                    .unwrap_or_default(),
                text(&watchdog, "endsWith").unwrap_or("undefined")
            ),
        };
        lines.push(label(
            "Watchdog",
            &format!(
                "{id}{ends}{}",
                if finished {
                    ". Delete it now."
                } else {
                    ". Delete it at finish, or at its end."
                }
            ),
        ));
    } else if status.get("watchdogDamaged").and_then(Value::as_bool) == Some(true) {
        lines.push(label(
            "Watchdog",
            ".100x/watchdog.json cannot be read. If your app still has a scheduled task for this run, delete it by hand, then run `100x watchdog clear`.",
        ));
    }
    if let Some(started_at) = text(status, "startedAt") {
        lines.push(label("Started", &ago(started_at, now_ms)));
    }
    lines.push(label(
        "Updated",
        &ago(text(status, "updatedAt").unwrap_or(""), now_ms),
    ));
    lines.join("\n")
}

pub const STATUS_USAGE: &str = "
100x status [--json]

Where this run stands. Stage and next step from .100x/STATE.md, asks open, decisions, git, review triage, whether the run is finished,
and any recorded watchdog. The scheduled watchdog message tells the agent to run this first.
";

/// `100x status`: the run in this folder, or a failure when there is none.
pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(argv, &[("json", false)], false)?;
    let Some(root) = paths::find_project_root(&ctx.cwd, &ctx.global) else {
        return Err(Fail::new(
            "No run in this folder, so there is nothing to report or continue. A run starts when the 100x skill is given a brief, and it runs `100x init` here.",
        ));
    };
    let now = Utc::now();
    let status = project_status(&root, &ctx.global, now);
    if parsed.flag("json") {
        ctx.say(
            serde_json::to_string_pretty(&status).map_err(|error| Fail::new(error.to_string()))?,
        );
    } else {
        ctx.say(format_status(&status, now.timestamp_millis()));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::run_in;
    use std::path::PathBuf;

    fn project(temp: &tempfile::TempDir) -> PathBuf {
        let root = temp.path().join("project");
        fs::create_dir_all(root.join(".100x")).expect("project");
        fs::write(
            root.join(".100x/STATE.md"),
            "# State\n\nStage: 3 Depth\nNext: pass 2\nOpen risks: none\n",
        )
        .expect("state");
        fs::write(
            root.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        root
    }

    #[test]
    fn the_status_reads_state_decisions_and_the_run_word() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = project(&temp);
        let global = temp.path().join("global");
        let now = DateTime::parse_from_rfc3339("2026-01-01T01:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let status = project_status(&root, &global, now);
        assert_eq!(text(&status, "stage"), Some("3 Depth"));
        assert_eq!(text(&status, "next"), Some("pass 2"));
        assert_eq!(number(&status, "stateBehindMinutes"), 0);
        assert_eq!(
            number(
                &status.get("decisions").expect("decisions").clone(),
                "count"
            ),
            1
        );
        assert_eq!(status["finished"], false);
        let shown = format_status(&status, now.timestamp_millis());
        assert!(shown.contains("Stage      3 Depth"), "{shown}");
        assert!(shown.contains("Next       pass 2"), "{shown}");
        assert!(shown.contains("Run        NOT FINISHED"), "{shown}");
    }

    #[test]
    fn a_state_file_with_invalid_utf8_is_read_lossily() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = project(&temp);
        fs::write(
            root.join(".100x/STATE.md"),
            b"# State\n\nStage: 3 D\xFFepth\nNext: pass 2\nOpen risks: none\n",
        )
        .expect("state");
        let status = project_status(&root, &temp.path().join("global"), Utc::now());
        assert_eq!(text(&status, "stage"), Some("3 D\u{fffd}epth"));
    }

    #[test]
    fn an_empty_risks_line_prints_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = project(&temp);
        fs::write(
            root.join(".100x/STATE.md"),
            "# State\n\nStage: 3 Depth\nNext: pass 2\nOpen risks: \n",
        )
        .expect("state");
        let now = Utc::now();
        let status = project_status(&root, &temp.path().join("global"), now);
        assert_eq!(text(&status, "risks"), Some(""));
        let shown = format_status(&status, now.timestamp_millis());
        assert!(!shown.contains("Risks"), "{shown}");
    }

    #[test]
    fn ago_names_minutes_hours_and_unknown_the_way_the_terminal_says_them() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .expect("now")
            .timestamp_millis();
        assert_eq!(ago("2026-01-01T11:59:50Z", now), "just now");
        assert_eq!(ago("2026-01-01T11:45:00Z", now), "15 minutes ago");
        assert_eq!(ago("2026-01-01T09:00:00Z", now), "3 hours ago");
        assert_eq!(ago("nope", now), "unknown");
    }

    #[test]
    fn a_clean_repo_has_no_uncommitted_changes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = project(&temp);
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["add", ".100x"]);
        git(&[
            "-c",
            "user.email=a@b.c",
            "-c",
            "user.name=A",
            "commit",
            "-qm",
            "first",
        ]);
        let status = project_status(&root, &temp.path().join("global"), Utc::now());
        assert_eq!(number(status.get("git").expect("git"), "dirty"), 0);
    }

    #[test]
    fn the_command_refuses_a_folder_with_no_run_and_prints_json_when_asked() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let (code, _, err) = run_in(temp.path(), &global, &["status"]);
        assert_eq!(code, 1);
        assert!(err.contains("No run in this folder"), "{err}");
        let root = project(&temp);
        let (code, out, err) = run_in(&root, &global, &["status", "--json"]);
        assert_eq!(code, 0, "{err}");
        let parsed: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(parsed["stage"], "3 Depth");
        assert_eq!(parsed["finished"], false);
    }

    #[test]
    fn a_numeric_watchdog_task_id_is_shown() {
        let shown = format_status(&json!({ "watchdog": { "scheduledTaskId": 42 } }), 0);
        assert!(
            shown.contains("Watchdog   42. Delete it at finish, or at its end."),
            "{shown}"
        );
        let shown = format_status(&json!({ "watchdog": { "scheduledTaskId": 0 } }), 0);
        assert!(!shown.contains("Watchdog"), "{shown}");
    }
}
