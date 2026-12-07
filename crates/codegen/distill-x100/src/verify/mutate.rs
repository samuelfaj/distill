// Modified for Distill by Samuel Fajreldines, 2026.
//! Planted defects that show a check can fail (upstream `lib/mutate.mjs`, `lib/mutate-all.mjs`, `100x verify mutate`).

mod all;
mod measure;
mod plan;
mod tokenizer;

use std::path::Path;

use chrono::Utc;
use serde_json::Value;

use crate::args;
use crate::verify;
use crate::{CmdResult, Ctx, Fail};

/// `100x verify mutate` with the words after `mutate`, in the project at `root`.
pub fn run(ctx: &mut Ctx<'_>, root: &Path, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[
            ("file", true),
            ("lines", true),
            ("max", true),
            ("seed", true),
            ("jobs", true),
            ("timeout", true),
            ("edits", true),
            ("min", true),
            ("replace-red", false),
            ("json", false),
            ("keep", false),
            ("all", false),
        ],
        true,
    )?;
    let rows = verify::read_ledger(root);
    let rest: Vec<String> = parsed.positionals.iter().skip(1).cloned().collect();
    if parsed.flag("all") {
        return all::run(ctx, root, &rows, &parsed, &rest);
    }
    let Some(id) = parsed.positionals.first() else {
        return Err(Fail::new(
            "Usage: 100x verify mutate <id> [--file <path>] [--lines <from>-<to>] [--max <n>] [--seed <n>] [--jobs <n>] [--timeout <seconds>] [--edits <file>] [--min <percent>] [--replace-red] [--json]. Or 100x verify mutate --all for every property. 100x verify --help says what each option does.",
        ));
    };
    let Some(row) = rows
        .iter()
        .find(|row| row.get("id").map(String::as_str) == Some(id.as_str()))
    else {
        return Err(Fail::new(format!(
            "no property called {id}. 100x verify status lists them."
        )));
    };
    let plan = plan::read_options(&parsed)?;
    if parsed.value("edits").is_some_and(|text| !text.is_empty())
        && (!parsed.values("file").is_empty() || plan.lines.is_some())
    {
        return Err(Fail::new(
            "--edits names its own files and places, so it does not take --file or --lines",
        ));
    }
    let options = measure::MeasureOptions {
        files: parsed.values("file").to_vec(),
        lines: plan.lines,
        max: plan.max,
        seed: plan.seed,
        jobs: plan.jobs,
        timeout_sec: plan.timeout_sec,
        edits_file: parsed.value("edits").map(str::to_owned),
        keep: parsed.flag("keep"),
        quiet: parsed.flag("json"),
    };
    let result = measure::measure(ctx, root, row, options)?;
    if !result.errors.is_empty() {
        let mut message = format!("{}.", result.errors.join(". "));
        if let Some(kept) = &result.kept {
            message.push_str(&format!(
                " The copies are kept in {}. Delete that folder when you are done with it.",
                kept.display()
            ));
        }
        return Err(Fail::new(message));
    }
    let saved = measure::record(
        root,
        row,
        &result,
        parsed.flag("replace-red"),
        None,
        Utc::now(),
    )?;
    if parsed.flag("json") {
        let mut value = result.json();
        if let Value::Object(map) = &mut value {
            map.insert(
                "written".into(),
                Value::Array(saved.written.iter().cloned().map(Value::from).collect()),
            );
            map.insert("note".into(), Value::from(saved.red_note.clone()));
        }
        ctx.say(
            serde_json::to_string_pretty(&value).map_err(|error| Fail::new(error.to_string()))?,
        );
    } else {
        let replaced = format!(
            "{}\nFull report: {}",
            saved.red_note,
            saved.written.first().map_or("", String::as_str)
        );
        ctx.say(measure::report(&result, Some(&replaced), None, true, true));
    }
    Ok(if measure::under_floor(&result, plan.min) {
        1
    } else {
        0
    })
}
