// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x verify mutate --all`: every property of the ledger, one report
//! (upstream `lib/mutate-all.mjs`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use chrono::Utc;
use serde_json::{Map, Value};

use super::measure::{LIMIT, MeasureOptions, Measured, measure, report, under_floor};
use super::plan;
use crate::args::Parsed;
use crate::tsv::Row;
use crate::{CmdResult, Ctx, Fail};

fn cell<'a>(row: &'a Row, key: &str) -> &'a str {
    row.get(key).map_or("", String::as_str)
}

/// Properties with the same command, covered code and level are one run.
pub fn group_rows(rows: &[Row]) -> Vec<Vec<Row>> {
    let mut groups: Vec<Vec<Row>> = Vec::new();
    let mut seen: HashMap<(String, Vec<String>, String), usize> = HashMap::new();
    for row in rows {
        if cell(row, "kind") == "waived"
            || cell(row, "command")
                .trim_matches(super::tokenizer::js_space)
                .is_empty()
        {
            continue;
        }
        let mut covers = crate::verify::split_covers(cell(row, "covers"));
        covers.sort();
        let key = (
            cell(row, "command")
                .trim_matches(super::tokenizer::js_space)
                .to_owned(),
            covers,
            cell(row, "level").to_owned(),
        );
        match seen.get(&key) {
            Some(index) => groups[*index].push(row.clone()),
            None => {
                seen.insert(key, groups.len());
                groups.push(vec![row.clone()]);
            }
        }
    }
    groups
}

pub struct Run {
    pub rows: Vec<Row>,
    pub result: Measured,
}

pub struct All {
    pub runs: Vec<Run>,
    pub waived: Vec<String>,
    pub total: usize,
}

fn measured(all: &All) -> Vec<&Run> {
    all.runs
        .iter()
        .filter(|run| run.result.errors.is_empty())
        .collect()
}

fn skipped(all: &All) -> Vec<&Run> {
    all.runs
        .iter()
        .filter(|run| !run.result.errors.is_empty())
        .collect()
}

/// A check that is red as it stands asks for work; a run under the floor does too.
pub fn needs_work(all: &All, min: Option<f64>) -> bool {
    if all
        .runs
        .iter()
        .any(|run| run.result.reason.as_deref() == Some("red"))
    {
        return true;
    }
    measured(all)
        .iter()
        .any(|run| under_floor(&run.result, min))
}

fn write_whole(root: &Path, all: &All, kept: &[String]) -> Result<String, Fail> {
    let file = crate::verify::mutation_file(root, "_all");
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&file, format!("{}\n", report_all(all, kept)))?;
    Ok(crate::paths::relative(root, &file))
}

const NEXT_ALL: &str = "next. Read the survivors, the weakest check first. For each one that is a gap in the check, add a case that fails with that defect in, then run this again. --min <percent> makes a score under it exit 1.";
const WAY_OUT: &str = "A property with no code to edit is measured on its own: 100x verify mutate <property> --edits <file>. --all takes no --edits and no --file.";

fn names(rows: &[Row]) -> String {
    let ids: Vec<&str> = rows.iter().map(|row| cell(row, "id")).collect();
    if ids.len() <= 3 {
        ids.join(", ")
    } else {
        format!("{} and {} more", ids[..2].join(", "), ids.len() - 2)
    }
}

fn percent(value: f64) -> String {
    let rounded = (value * 1000.0).round() / 10.0;
    if rounded.fract() == 0.0 && rounded.abs() < 1e21 {
        format!("{rounded:.0}%")
    } else {
        format!("{rounded}%")
    }
}

fn first_line(run: &Run) -> String {
    let first = run
        .result
        .errors
        .first()
        .map(String::as_str)
        .unwrap_or_default();
    first
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_end_matches(" Its last lines:")
        .to_owned()
}

fn shown(result: &Measured) -> String {
    match result.score {
        None => "none".to_owned(),
        Some(score) => {
            if result.timed_out > 0 {
                format!(
                    "{} ({} without {} that ran out of time)",
                    percent(score),
                    percent(result.score_without_timeouts.unwrap_or(0.0)),
                    result.timed_out
                )
            } else {
                percent(score)
            }
        }
    }
}

/// The whole report.
pub fn report_all(all: &All, kept: &[String]) -> String {
    let ran = measured(all);
    let stopped = skipped(all);
    let mut out = vec!["mutate --all".to_owned()];
    let rows_ran: usize = ran.iter().map(|run| run.rows.len()).sum();
    out.push(format!(
        "{rows_ran} of {} properties measured in {} run{}. Properties with the same command, the same covered code and the same level are one run.",
        all.total,
        ran.len(),
        if ran.len() == 1 { "" } else { "s" }
    ));
    if !all.waived.is_empty() {
        out.push(format!(
            "{} waived propert{} no code to measure.",
            all.waived.len(),
            if all.waived.len() == 1 {
                "y has"
            } else {
                "ies have"
            }
        ));
    }
    if !stopped.is_empty() {
        let count: usize = stopped.iter().map(|run| run.rows.len()).sum();
        out.push(format!(
            "{count} propert{} not measured. Each is listed below with the reason.",
            if stopped.len() == 1 && stopped[0].rows.len() == 1 {
                "y was"
            } else {
                "ies were"
            }
        ));
    }
    if !ran.is_empty() {
        struct Row {
            sort: f64,
            score: String,
            killed: String,
            survived: String,
            planted: String,
            names: String,
        }
        let mut table: Vec<Row> = ran
            .iter()
            .map(|run| Row {
                sort: run.result.score_without_timeouts.unwrap_or(2.0),
                score: shown(&run.result),
                killed: run.result.killed.to_string(),
                survived: run.result.survived.to_string(),
                planted: run.result.planted.to_string(),
                names: names(&run.rows),
            })
            .collect();
        table.sort_by(|one, other| {
            one.sort
                .partial_cmp(&other.sort)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let head = ["score", "killed", "survived", "planted", "properties"];
        let width = |index: usize| {
            table
                .iter()
                .map(|item| match index {
                    0 => item.score.chars().count(),
                    1 => item.killed.chars().count(),
                    2 => item.survived.chars().count(),
                    3 => item.planted.chars().count(),
                    _ => item.names.chars().count(),
                })
                .chain(std::iter::once(head[index].len()))
                .max()
                .unwrap_or(0)
        };
        let widths = [width(0), width(1), width(2), width(3)];
        let line = |item: &Row| {
            format!(
                "{:>w0$}  {:>w1$}  {:>w2$}  {:>w3$}  {}",
                item.score,
                item.killed,
                item.survived,
                item.planted,
                item.names,
                w0 = widths[0],
                w1 = widths[1],
                w2 = widths[2],
                w3 = widths[3]
            )
        };
        let lined = |cells: &[&str]| {
            cells
                .iter()
                .enumerate()
                .map(|(index, cell)| format!("{cell:>width$}", width = width(index)))
                .collect::<Vec<_>>()
                .join("  ")
        };
        out.push(String::new());
        out.push("From the weakest check to the strongest.".to_owned());
        out.push(format!(
            "{}  properties",
            lined(&[head[0], head[1], head[2], head[3]])
        ));
        out.extend(table.iter().map(line));
    }
    for (number, run) in ran.iter().enumerate() {
        out.push(String::new());
        out.push(format!(
            "run {} of {}. {} propert{}: {}",
            number + 1,
            ran.len(),
            run.rows.len(),
            if run.rows.len() == 1 { "y" } else { "ies" },
            run.rows
                .iter()
                .map(|row| cell(row, "id"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        out.push(format!("$ {}", cell(&run.rows[0], "command")));
        out.push(report(
            &run.result,
            None,
            Some(&format!("mutate {}", cell(&run.rows[0], "id"))),
            false,
            false,
        ));
    }
    if ran.iter().any(|run| run.result.survived > 0) {
        out.push(String::new());
        out.push(NEXT_ALL.to_owned());
    }
    if !stopped.is_empty() {
        out.push(String::new());
        out.push("not measured".to_owned());
        for run in &stopped {
            out.push(format!(
                "  {}. {}",
                run.rows
                    .iter()
                    .map(|row| cell(row, "id"))
                    .collect::<Vec<_>>()
                    .join(", "),
                first_line(run)
            ));
        }
        if stopped
            .iter()
            .any(|run| run.result.reason.as_deref() == Some("no-code"))
        {
            out.push(String::new());
            out.push(WAY_OUT.to_owned());
        }
    }
    if !kept.is_empty() {
        out.push(String::new());
        out.push(format!(
            "{} failing run{} typed by hand {} kept: {}{}. Add --replace-red to replace them with the first defect each run caught.",
            kept.len(),
            if kept.len() == 1 { "" } else { "s" },
            if kept.len() == 1 { "was" } else { "were" },
            kept.iter().take(8).cloned().collect::<Vec<_>>().join(", "),
            if kept.len() > 8 {
                format!(" and {} more", kept.len() - 8)
            } else {
                String::new()
            }
        ));
    }
    out.push(String::new());
    out.push(LIMIT.to_owned());
    out.join("\n")
}

/// The whole run as JSON, with no defect output.
pub fn all_json(all: &All, written: &[String], kept: &[String]) -> Value {
    let mut map = Map::new();
    map.insert("properties".into(), Value::from(all.total));
    map.insert(
        "waived".into(),
        Value::Array(all.waived.iter().cloned().map(Value::from).collect()),
    );
    let runs = all
        .runs
        .iter()
        .map(|run| {
            let mut item = Map::new();
            item.insert(
                "rows".into(),
                Value::Array(
                    run.rows
                        .iter()
                        .map(|row| Value::from(cell(row, "id")))
                        .collect(),
                ),
            );
            if !run.result.errors.is_empty() {
                item.insert("command".into(), Value::from(cell(&run.rows[0], "command")));
                item.insert("notMeasured".into(), Value::from(first_line(run)));
                item.insert(
                    "reason".into(),
                    run.result
                        .reason
                        .as_ref()
                        .map_or(Value::Null, |reason| Value::from(reason.clone())),
                );
            } else {
                for (key, value) in run.result.counts_json() {
                    if key != "errors" {
                        item.insert(key, value);
                    }
                }
                item.insert(
                    "defects".into(),
                    Value::Array(run.result.results.iter().map(|item| item.json()).collect()),
                );
            }
            Value::Object(item)
        })
        .collect();
    map.insert("runs".into(), Value::Array(runs));
    map.insert(
        "written".into(),
        Value::Array(written.iter().cloned().map(Value::from).collect()),
    );
    map.insert(
        "typedByHand".into(),
        Value::Array(kept.iter().cloned().map(Value::from).collect()),
    );
    Value::Object(map)
}

fn ids(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| cell(row, "id"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The command: measure every property, write what was found, and say it.
pub fn run(
    ctx: &mut Ctx<'_>,
    root: &Path,
    rows: &[Row],
    values: &Parsed,
    rest: &[String],
) -> CmdResult {
    if !rest.is_empty()
        || !values.values("file").is_empty()
        || values.value("lines").is_some()
        || values.value("edits").is_some_and(|text| !text.is_empty())
        || values.flag("keep")
    {
        return Err(Fail::new(
            "--all measures every property as the ledger covers it, so it takes no property id and none of --file, --lines, --edits and --keep. To use them, name one property: 100x verify mutate <id> --lines 3-9.",
        ));
    }
    let plan = plan::read_options(values)?;
    let quiet = values.flag("json");
    let groups = group_rows(rows);
    let total = rows.len();
    let waived: Vec<String> = rows
        .iter()
        .filter(|row| cell(row, "kind") == "waived")
        .map(|row| cell(row, "id").to_owned())
        .collect();
    let mut all = All {
        runs: Vec::new(),
        waived,
        total,
    };
    let mut written = Vec::new();
    let mut kept = Vec::new();
    // One progress clock for the whole `--all`, as upstream's one writer has.
    let progress_clock = std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now()));
    for (index, group) in groups.iter().enumerate() {
        if !quiet {
            ctx.warn(format!(
                "measuring {} of {}: {}",
                index + 1,
                groups.len(),
                ids(group)
            ));
        }
        let mut result = measure(
            ctx,
            root,
            &group[0],
            MeasureOptions {
                files: Vec::new(),
                lines: None,
                max: plan.max,
                seed: plan.seed,
                jobs: plan.jobs,
                timeout_sec: plan.timeout_sec,
                edits_file: None,
                keep: false,
                quiet,
                progress_clock: Some(std::sync::Arc::clone(&progress_clock)),
            },
        )?;
        if result.errors.is_empty() {
            let first = cell(&group[0], "id").to_owned();
            let now = Utc::now();
            for (index, row) in group.iter().enumerate() {
                let shared = (index != 0).then_some(first.as_str());
                let saved = super::measure::record(
                    root,
                    row,
                    &result,
                    values.flag("replace-red"),
                    shared,
                    now,
                )?;
                written.extend(saved.written);
                if saved.kept {
                    kept.push(cell(row, "id").to_owned());
                }
            }
            for item in &mut result.results {
                item.output.clear();
            }
            all.runs.push(Run {
                rows: group.clone(),
                result,
            });
        } else {
            all.runs.push(Run {
                rows: group.clone(),
                result,
            });
        }
    }
    if all.runs.is_empty() {
        return Err(Fail::new(
            "the ledger holds no property with a command to measure. Add one with 100x verify add.",
        ));
    }
    written.push(write_whole(root, &all, &kept)?);
    let text = if quiet {
        serde_json::to_string_pretty(&all_json(&all, &written, &kept))
            .map_err(|error| Fail::new(error.to_string()))?
    } else {
        format!(
            "{}\n\nThe whole report is in {}.",
            report_all(&all, &kept),
            written.last().map_or("", String::as_str)
        )
    };
    ctx.say(text);
    Ok(if needs_work(&all, plan.min) { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pairs: &[(&str, &str)]) -> Row {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn properties_with_the_same_command_code_and_level_are_one_run_in_ledger_order() {
        let rows = vec![
            row(&[
                ("id", "a"),
                ("kind", "invariant"),
                ("command", "node x.mjs"),
                ("covers", "lib/b.mjs,lib/a.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "b"),
                ("kind", "state"),
                ("command", " node x.mjs "),
                ("covers", "./lib/a.mjs,lib/b.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "c"),
                ("kind", "invariant"),
                ("command", "node x.mjs"),
                ("covers", "lib/a.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "d"),
                ("kind", "invariant"),
                ("command", "node y.mjs"),
                ("covers", "lib/a.mjs,lib/b.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "e"),
                ("kind", "waived"),
                ("command", "node x.mjs"),
                ("covers", "lib/a.mjs,lib/b.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "f"),
                ("kind", "invariant"),
                ("command", ""),
                ("covers", "lib/a.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "g"),
                ("kind", "invariant"),
                ("command", "node x.mjs"),
                ("covers", "lib/a.mjs,lib/b.mjs"),
                ("level", "exhaustive"),
            ]),
            row(&[
                ("id", "h"),
                ("kind", "invariant"),
                ("command", "node x.mjs"),
                ("covers", "lib/b.mjs,lib/a.mjs"),
                ("level", "exhaustive"),
            ]),
        ];
        let grouped = group_rows(&rows);
        let groups: Vec<Vec<&str>> = grouped
            .iter()
            .map(|group| group.iter().map(|row| cell(row, "id")).collect())
            .collect();
        assert_eq!(
            groups,
            vec![vec!["a", "b"], vec!["c"], vec!["d"], vec!["g", "h"]]
        );
    }

    #[test]
    fn javascript_trim_decides_an_empty_command_and_the_group_key() {
        let rows = vec![
            row(&[
                ("id", "a"),
                ("kind", "invariant"),
                ("command", "node x.mjs"),
                ("covers", "lib/a.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "b"),
                ("kind", "invariant"),
                ("command", "\u{feff}node x.mjs"),
                ("covers", "lib/a.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "c"),
                ("kind", "invariant"),
                ("command", "\u{85}"),
                ("covers", "lib/a.mjs"),
                ("level", "sampled"),
            ]),
            row(&[
                ("id", "d"),
                ("kind", "invariant"),
                ("command", "\u{feff} "),
                ("covers", "lib/a.mjs"),
                ("level", "sampled"),
            ]),
        ];
        let grouped = group_rows(&rows);
        let groups: Vec<Vec<&str>> = grouped
            .iter()
            .map(|group| group.iter().map(|row| cell(row, "id")).collect())
            .collect();
        assert_eq!(groups, vec![vec!["a", "b"], vec!["c"]]);
    }

    fn result(id: &str, killed: usize, survived: usize, timed_out: usize) -> Measured {
        let ran = killed + survived;
        Measured {
            id: id.to_owned(),
            command: "node x.mjs".to_owned(),
            files: vec!["lib/a.mjs".to_owned()],
            seed: 1.0,
            max: Some(300.0),
            possible: ran,
            planted: ran,
            killed,
            survived,
            timed_out,
            score: (ran > 0).then(|| killed as f64 / ran as f64),
            score_without_timeouts: (ran > 0)
                .then(|| (killed as f64 - timed_out as f64) / ran as f64),
            ..Measured::default()
        }
    }

    fn one(id: &str) -> Vec<Row> {
        vec![row(&[("id", id), ("command", "node x.mjs")])]
    }

    #[test]
    fn the_whole_report_lists_the_weakest_check_first_and_counts_timeouts_beside_the_score() {
        let all = All {
            total: 2,
            waived: Vec::new(),
            runs: vec![
                Run {
                    rows: one("steady"),
                    result: result("steady", 9, 1, 0),
                },
                Run {
                    rows: one("hangs"),
                    result: result("hangs", 10, 0, 8),
                },
            ],
        };
        let text = report_all(&all, &[]);
        let table: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("  steady") || line.contains("  hangs"))
            .collect();
        assert_eq!(table.len(), 2, "{text}");
        assert!(
            table[0].starts_with("100% (20% without 8 that ran out of time)")
                && table[0].ends_with("  hangs"),
            "{table:?}"
        );
        assert!(
            table[1].contains("90%") && table[1].ends_with("  steady"),
            "{table:?}"
        );
        assert!(text.contains("score     10 of 10 caught of the defects that ran, 100%. Without the 8 that only ran out of time: 2 of 10, 20%."));
        assert!(!needs_work(&all, Some(15.0)));
        assert!(needs_work(&all, Some(30.0)));
        assert!(!needs_work(&all, None));
    }

    #[test]
    fn a_red_check_asks_for_work_with_no_floor_and_a_missing_code_run_does_not() {
        let red = All {
            total: 1,
            waived: Vec::new(),
            runs: vec![Run {
                rows: one("red"),
                result: Measured {
                    errors: vec!["the check is red".to_owned()],
                    reason: Some("red".to_owned()),
                    ..Measured::default()
                },
            }],
        };
        assert!(needs_work(&red, None));
        let bare = All {
            total: 1,
            waived: Vec::new(),
            runs: vec![Run {
                rows: one("notes"),
                result: Measured {
                    errors: vec!["no code to edit".to_owned()],
                    reason: Some("no-code".to_owned()),
                    ..Measured::default()
                },
            }],
        };
        assert!(!needs_work(&bare, Some(100.0)));
    }

    #[test]
    fn a_not_measured_run_is_named_with_the_first_sentence_of_its_reason() {
        let all = All {
            total: 1,
            waived: Vec::new(),
            runs: vec![Run {
                rows: one("broken"),
                result: Measured {
                    errors: vec![
                        "the check is red on the code as it is (exit 1). Its last lines:\n    FAIL"
                            .to_owned(),
                    ],
                    reason: Some("red".to_owned()),
                    ..Measured::default()
                },
            }],
        };
        let text = report_all(&all, &[]);
        assert!(text.contains("not measured"));
        assert!(text.contains("  broken. the check is red on the code as it is (exit 1)"));
    }
}
