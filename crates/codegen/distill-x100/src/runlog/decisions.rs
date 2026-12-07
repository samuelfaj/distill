// Modified for Distill by Samuel Fajreldines, 2026.
//! The decisions log, `.100x/decisions.tsv` (upstream `lib/decisions.mjs`, `100x log`).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};

use crate::{CmdResult, Ctx, Fail, args, paths, tsv};

pub const USAGE: &str = "
100x log <phase> <decision> <why> [evidence] [result]
100x log --start <run-id>
100x log --tail <N>

One row per decision. Phase is a short word such as start, core, build, polish, must-not-break, review, ship, pivot, cut.
Evidence says how you know. Leave it out and the row is stored as a guess.
Options. --file <path>. Default is .100x/decisions.tsv in the current project, or $X100_DECISIONS.
Cells are flattened to one line. Cells that start with = + - @ get a leading quote.
The file keeps UTC times, and --tail shows them in the time zone of this machine.
";

pub const COLUMNS: [&str; 6] = ["ts", "phase", "decision", "why", "evidence", "result"];

/// A value as one safe cell.
pub fn cell(value: &str) -> String {
    tsv::cell(value)
}

/// UTC ISO time without milliseconds, `2026-12-06T10:49:31Z`.
pub fn timestamp(now: DateTime<Utc>) -> String {
    tsv::timestamp(now)
}

/// One row a caller wants appended. `evidence` and `result` may be left out.
#[derive(Debug, Clone, Default)]
pub struct DecisionRow {
    pub phase: String,
    pub decision: String,
    pub why: String,
    pub evidence: Option<String>,
    pub result: Option<String>,
}

/// Appends one row, writing the header first when the file is new or empty.
pub fn append_row(file: &Path, row: &DecisionRow, now: DateTime<Utc>) -> Result<String, Fail> {
    for (key, value) in [
        ("phase", row.phase.as_str()),
        ("decision", row.decision.as_str()),
        ("why", row.why.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(Fail::new(format!("a decision row needs {key}")));
        }
    }
    let evidence = row.evidence.as_deref().map(str::trim).unwrap_or("");
    let result = row.result.as_deref().map(str::trim).unwrap_or("");
    let mut cells = tsv::Row::new();
    cells.insert("ts".to_owned(), timestamp(now));
    cells.insert("phase".to_owned(), row.phase.clone());
    cells.insert("decision".to_owned(), row.decision.clone());
    cells.insert("why".to_owned(), row.why.clone());
    cells.insert(
        "evidence".to_owned(),
        if evidence.is_empty() {
            "guess, no evidence yet".to_owned()
        } else {
            evidence.to_owned()
        },
    );
    cells.insert(
        "result".to_owned(),
        if result.is_empty() {
            "open".to_owned()
        } else {
            result.to_owned()
        },
    );
    tsv::append(file, &COLUMNS, &cells)
}

/// The rows of `file` after the header, each with every column.
pub fn read_rows(file: &Path) -> Vec<tsv::Row> {
    tsv::read(file, &COLUMNS)
}

/// A goal row also has the phase start, so the phase alone does not say where a run began.
pub fn is_run_start(row: &tsv::Row) -> bool {
    if row.get("phase").map(String::as_str) != Some("start") {
        return false;
    }
    let decision = row.get("decision").map(String::as_str).unwrap_or("");
    let Some(rest) = decision.strip_prefix("Run ") else {
        return false;
    };
    let Some((id, tail)) = rest.split_once(' ') else {
        return false;
    };
    !id.is_empty() && !id.chars().any(char::is_whitespace) && tail.starts_with("began.")
}

/// Writes this row, naming the range of rows before it.
pub fn start_row(file: &Path, run_id: &str, now: DateTime<Utc>) -> Result<String, Fail> {
    let rows = read_rows(file);
    let before = match (rows.first(), rows.last()) {
        (Some(first), Some(last)) => format!(
            "{} to {}",
            first.get("ts").map(String::as_str).unwrap_or(""),
            last.get("ts").map(String::as_str).unwrap_or("")
        ),
        _ => "none".to_owned(),
    };
    append_row(
        file,
        &DecisionRow {
            phase: "start".to_owned(),
            decision: format!("Run {run_id} began. Rows before this one, {before}."),
            why: "First row of this run, so the trail shows where it picked up.".to_owned(),
            evidence: Some(run_id.to_owned()),
            result: Some("ok".to_owned()),
        },
        now,
    )
}

/// The file keeps UTC, which every machine reads the same way. A person reads the clock on the wall.
pub fn local_time(ts: &str) -> String {
    match DateTime::parse_from_rfc3339(ts) {
        Ok(date) => date
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        Err(_) => ts.to_owned(),
    }
}

fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    format!(
        "{}…",
        text.chars()
            .take(width.saturating_sub(1))
            .collect::<String>()
    )
}

pub fn format_rows(rows: &[tsv::Row]) -> String {
    format_rows_width(rows, 110)
}

fn format_rows_width(rows: &[tsv::Row], width: usize) -> String {
    rows.iter()
        .map(|row| {
            let get = |key: &str| row.get(key).map(String::as_str).unwrap_or("");
            format!(
                "{:<20}  {:<10} {}\n{}why {}\n{}evidence {} | {}",
                local_time(get("ts")),
                get("phase"),
                clip(get("decision"), width),
                " ".repeat(22),
                clip(get("why"), width),
                " ".repeat(22),
                clip(get("evidence"), width),
                get("result")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn js_number(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[("file", true), ("tail", true), ("start", true)],
        true,
    )?;
    let root = paths::find_project_root(&ctx.cwd, &ctx.global);
    let env_file = std::env::var_os("X100_DECISIONS");
    // An empty --file or $X100_DECISIONS is no path at all, not a reason to fall back to the project.
    let chosen = match parsed.value("file") {
        Some(file) => Some(PathBuf::from(file)),
        None => match &env_file {
            Some(file) => Some(PathBuf::from(file)),
            None => root
                .as_ref()
                .map(|root| paths::project_file(root, &["decisions.tsv"])),
        },
    };
    let Some(file) = chosen.filter(|file| !file.as_os_str().is_empty()) else {
        return Err(Fail::new(
            "No .100x folder found here. Run `100x init` in the project, or pass --file.",
        ));
    };

    if let Some(tail) = parsed.value("tail") {
        let count = js_number(tail);
        if !count.is_finite() || count.fract() != 0.0 || count < 1.0 {
            return Err(Fail::new("--tail needs a positive whole number."));
        }
        let rows = read_rows(&file);
        let take = (count as usize).min(rows.len());
        let shown = format_rows(&rows[rows.len() - take..]);
        ctx.say(if shown.is_empty() {
            "(no rows yet)"
        } else {
            &shown
        });
        return Ok(0);
    }

    if let Some(run_id) = parsed.value("start") {
        start_row(&file, run_id, Utc::now())?;
        ctx.say(format!("logged start row for {run_id}"));
        return Ok(0);
    }

    let phase = parsed.positionals.first().cloned().unwrap_or_default();
    let row = DecisionRow {
        phase: phase.clone(),
        decision: parsed.positionals.get(1).cloned().unwrap_or_default(),
        why: parsed.positionals.get(2).cloned().unwrap_or_default(),
        evidence: parsed.positionals.get(3).cloned(),
        result: parsed.positionals.get(4).cloned(),
    };
    append_row(&file, &row, Utc::now()).map_err(|fail| {
        Fail::new(format!(
            "{}. Usage: 100x log <phase> <decision> <why> [evidence] [result]",
            fail.message
        ))
    })?;

    // The run joins the report from its first decision, so a night that stops half way is still listed.
    let own_file =
        parsed.value("file").is_none() && env_file.as_deref().is_none_or(|file| file.is_empty());
    if own_file && let Some(root) = &root {
        crate::runlog::in_progress::track(root, &ctx.global)?;
    }
    ctx.say(format!("logged {phase} to {}", file.display()));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::run_in;

    fn now(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    fn row(phase: &str, decision: &str, why: &str) -> DecisionRow {
        DecisionRow {
            phase: phase.to_owned(),
            decision: decision.to_owned(),
            why: why.to_owned(),
            evidence: None,
            result: None,
        }
    }

    #[test]
    fn the_first_row_writes_the_header_once() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("d.tsv");
        append_row(
            &file,
            &row("build", "one", "because"),
            now("2026-01-01T00:00:00Z"),
        )
        .expect("append");
        append_row(
            &file,
            &row("build", "two", "because"),
            now("2026-01-01T00:00:00Z"),
        )
        .expect("append");
        let text = std::fs::read_to_string(&file).expect("read");
        let lines: Vec<&str> = text.trim().split('\n').collect();
        assert_eq!(lines[0], "ts\tphase\tdecision\twhy\tevidence\tresult");
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines.iter().filter(|line| line.starts_with("ts\t")).count(),
            1
        );
    }

    #[test]
    fn cells_are_flattened_and_formulas_are_defused() {
        assert_eq!(cell("a\tb\nc"), "a b c");
        assert_eq!(cell("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(cell("-1 row"), "'-1 row");
        assert_eq!(cell("plain"), "plain");
    }

    #[test]
    fn a_row_without_phase_decision_or_why_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("d.tsv");
        let fail = append_row(&file, &row("build", "x", ""), now("2026-01-01T00:00:00Z"))
            .expect_err("refused");
        assert!(fail.message.contains("needs why"));
        assert!(!file.exists());
    }

    #[test]
    fn missing_evidence_is_stored_as_a_guess_and_missing_result_as_open() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("d.tsv");
        append_row(&file, &row("build", "x", "y"), now("2026-01-01T00:00:00Z")).expect("append");
        let rows = read_rows(&file);
        assert_eq!(
            rows[0].get("evidence").map(String::as_str),
            Some("guess, no evidence yet")
        );
        assert_eq!(rows[0].get("result").map(String::as_str), Some("open"));
    }

    #[test]
    fn a_short_hand_written_row_reads_with_every_column() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("d.tsv");
        std::fs::write(
            &file,
            "ts\tphase\tdecision\twhy\tevidence\tresult\ngarbage\nlooks like a row\tbuild\n",
        )
        .expect("write");
        let rows = read_rows(&file);
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.len(), COLUMNS.len());
        }
        assert_eq!(
            rows[1].get("ts").map(String::as_str),
            Some("looks like a row")
        );
    }

    #[test]
    fn a_run_start_needs_one_space_and_a_plain_run_id() {
        let row = |decision: &str| {
            let mut row = tsv::Row::new();
            row.insert("phase".to_owned(), "start".to_owned());
            row.insert("decision".to_owned(), decision.to_owned());
            row
        };
        assert!(is_run_start(&row(
            "Run a began. Rows before this one, none."
        )));
        assert!(!is_run_start(&row("Run  a began.")));
        assert!(!is_run_start(&row("Run\ta began.")));
        assert!(!is_run_start(&row("Run a\tbegan.")));
        assert!(!is_run_start(&row("Run  began.")));
    }

    #[test]
    fn a_start_row_names_the_range_of_rows_before_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("d.tsv");
        start_row(&file, "run-a", now("2026-01-01T00:00:00Z")).expect("start");
        append_row(&file, &row("build", "x", "y"), now("2026-01-01T01:00:00Z")).expect("append");
        start_row(&file, "run-b", now("2026-01-02T00:00:00Z")).expect("start");
        let rows = read_rows(&file);
        assert!(
            rows[0]
                .get("decision")
                .is_some_and(|text| text.contains("Rows before this one, none"))
        );
        assert!(
            rows[2].get("decision").is_some_and(|text| {
                text.contains("2026-01-01T00:00:00Z to 2026-01-01T01:00:00Z")
            })
        );
        assert_eq!(rows[2].get("evidence").map(String::as_str), Some("run-b"));
        assert!(is_run_start(&rows[2]));
    }

    #[test]
    fn the_log_command_finds_the_project_file_and_tails_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        let sub = project.join("src");
        std::fs::create_dir_all(&sub).expect("src");
        let global = temp.path().join("global");
        let (code, _, err) = run_in(
            &sub,
            &global,
            &[
                "log",
                "core",
                "Chose the card layout",
                "It scans fastest on a phone",
                "screenshot 390x844",
                "ship",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let (code, out, err) = run_in(&sub, &global, &["log", "--tail", "5"]);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("Chose the card layout"));
        assert!(out.contains("It scans fastest on a phone"));
    }

    #[test]
    fn an_empty_file_value_is_a_missing_file_for_tail_and_append() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, out, err) = run_in(
            temp.path(),
            temp.path(),
            &["log", "--file", "", "--tail", "5"],
        );
        assert_ne!(code, 0);
        assert!(err.contains("No .100x folder found here"), "{err}");
        assert!(!out.contains("no rows yet"));
        let (code, _, err) = run_in(
            temp.path(),
            temp.path(),
            &["log", "--file", "", "build", "x", "y"],
        );
        assert_ne!(code, 0);
        assert!(err.contains("No .100x folder found here"), "{err}");
    }

    #[test]
    fn the_log_command_outside_a_project_explains_what_to_do() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, _, err) = run_in(temp.path(), temp.path(), &["log", "build", "x", "y"]);
        assert_ne!(code, 0);
        assert!(err.contains("100x init"));
    }
}
