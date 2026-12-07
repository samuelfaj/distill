// Modified for Distill by Samuel Fajreldines, 2026.
//! Closing a run and its report (upstream `lib/finish.mjs`, `lib/report.mjs`).

use std::fs;
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use crate::gallery::closing_line::closing_line_of;
use crate::gallery::registry;
use crate::project::{
    finished_marker, read_run, require_root, state_file, write_finished, write_run,
};
use crate::review::core::check_triage;
use crate::review::rounds::{close_round, planned_rounds};
use crate::runlog::runfile::list_problems;
use crate::{CmdResult, Ctx, Fail, args, config};

pub mod checks;
pub mod facts;
pub mod html;
pub mod report;

pub const FINISH_USAGE: &str = "
100x finish [--check] [--json]
100x finish --show

Closes a run. Reads .100x/run.json and the Asks ledger in .100x/project.md, refuses to finish while anything
required is missing or an ask is still open, then copies the hero screenshot, writes the report as a page (.100x/REPORT.html) and as
markdown (.100x/REPORT.md), adds the run to the registry behind the report page (~/.100x/runs.jsonl) and prints the summary to send as the final message.
The last line it prints is the closing line: the mode, who worked and a light, as in \"100x-solo: single agent enforced; <who worked>. green light, self-judged\".
The mode and the light come from the run. The words in the middle are the `lineup` the agent wrote with `100x run set lineup \"<text>\"` (one line, 100 characters), or what 100x recorded.
--check validates only, and also reads the pitch, the moment, the reason for the verdict, the first steps and the next asks with the
writing tool, naming stock phrases as warnings. Exit code 1 when something blocks the finish.
--show prints the final message of a run that is already finished, once more, and writes nothing: the summary, the warnings as the check reads them now,
the pointer to the report and the closing line, built again from the run as it is saved now, so a fact set after the finish shows in it. It is for the one time your app asks for the reply again, and it is the only
way to say it again: a second `100x finish` checks and writes the whole run again. It refuses a run that is not finished, and it takes no other flag.
";

pub const REPORT_USAGE: &str = "
100x report [--print]

Rebuilds this run's own report, .100x/REPORT.md and the page .100x/REPORT.html, from run.json, the Asks ledger, the latest matrix and the decisions log.
Safe to run at any time. Missing parts show as unknown. --print also prints the markdown report.
The page with every finished run is made by 100x morning. That is the page the owner opens by calling 100x-report.
";

#[derive(Debug, Clone)]
pub struct Finished {
    pub entry: Value,
    pub warnings: Vec<String>,
    pub reminders: Vec<String>,
    pub summary: String,
}

fn now_iso(now: chrono::DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
}

const WATCHDOG_RECORD: &str = "A watchdog record is in .100x/watchdog.json. Delete its scheduled task, then run `100x watchdog clear`.";

fn read_watchdog(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn watchdog_reminder(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(watchdog) if !watchdog.is_null() => {
            let task = watchdog
                .get("scheduledTaskId")
                .and_then(|id| match id {
                    Value::String(text) if !text.is_empty() => Some(text.clone()),
                    Value::Number(number) => {
                        (number.as_f64() != Some(0.0)).then(|| number.to_string())
                    }
                    Value::Bool(true) => Some("true".to_owned()),
                    _ => None,
                })
                .map(|task| format!(" as {task}"))
                .unwrap_or_default();
            format!(
                "A watchdog is armed{task}. Delete that scheduled task with your app's own tool, then run `100x watchdog clear`."
            )
        }
        _ => WATCHDOG_RECORD.to_owned(),
    }
}

fn remove_finished_marker(marker: &Path) -> Result<(), Fail> {
    match fs::remove_file(marker) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Closes the run: copies the hero, writes both reports, registers it, and writes the marker last.
pub fn finish_run(
    root: &Path,
    global: &Path,
    now: chrono::DateTime<Utc>,
) -> Result<Finished, Fail> {
    let checked = checks::validate_run(root, global, now)?;
    if !checked.errors.is_empty() {
        return Err(Fail::new(format!(
            "Cannot finish. {} problem{}.\n{}",
            checked.errors.len(),
            if checked.errors.len() == 1 { "" } else { "s" },
            checked
                .errors
                .iter()
                .map(|error| format!("- {error}"))
                .collect::<Vec<_>>()
                .join("\n")
        )));
    }
    let run = checked.run.clone().unwrap_or(Value::Null);
    let marker = state_file(root, &["finished.json"]);
    remove_finished_marker(&marker)?;
    if run
        .get("review")
        .and_then(|review| review.get("status"))
        .and_then(Value::as_str)
        == Some("reviewed")
    {
        let review = config::load(root, global)
            .map(|loaded| {
                loaded
                    .effective
                    .get("review")
                    .cloned()
                    .unwrap_or(Value::Null)
            })
            .unwrap_or(Value::Null);
        let triage = check_triage(root);
        close_round(root, planned_rounds(root, &review), &triage.outcome(), now)?;
    }
    let hero = run.get("hero").and_then(Value::as_str).unwrap_or("");
    let source = dunce::canonicalize(root.join(hero))
        .map_err(|error| Fail::new(format!("hero {hero} does not exist: {error}")))?;
    let rel = checks::hero_rel(root, &run);
    let copy = root.join(&rel);
    let same = dunce::canonicalize(&copy).ok().as_deref() == Some(source.as_path());
    if !copy.exists() || !same {
        fs::copy(&source, &copy)?;
    }
    let mut entry = checks::entry_for(root, global, &run, now);
    if let Value::Object(map) = &mut entry {
        map.insert("heroRel".to_owned(), Value::String(rel));
        map.insert("finishedAt".to_owned(), Value::String(now_iso(now)));
    }
    write_run(root, &entry)?;
    fs::write(
        state_file(root, &["REPORT.md"]),
        report::build_report(root, global, &entry),
    )?;
    fs::write(
        state_file(root, &["REPORT.html"]),
        report::html_for(root, global, &entry),
    )?;
    registry::upsert(global, &entry)?;
    // The marker goes last: a finish that failed partway leaves no marker.
    write_finished(
        root,
        &json!({
            "runId": entry.get("id").cloned().unwrap_or(Value::Null),
            "finishedAt": now_iso(now),
            "verdict": entry.get("verdict").cloned().unwrap_or(Value::Null),
        }),
    )?;
    let mut reminders = Vec::new();
    let watchdog = state_file(root, &["watchdog.json"]);
    match read_watchdog(&watchdog) {
        Some(text) => reminders.push(watchdog_reminder(&text)),
        None if watchdog.exists() => reminders.push(WATCHDOG_RECORD.to_owned()),
        None => {}
    }
    Ok(Finished {
        summary: report::chat_summary(&entry, global),
        entry,
        warnings: checked.warnings,
        reminders,
    })
}

/// Rebuilds one run's page, as `refreshReports` does for one entry.
pub fn refresh_report(root: &Path, state_dir: &Path) -> Result<(), Fail> {
    checks::refresh_checked(root, state_dir)
}

fn send(
    ctx: &mut Ctx<'_>,
    root: &Path,
    entry: &Value,
    summary: &str,
    warnings: &[String],
    reminders: &[String],
) {
    ctx.say(summary);
    for warning in warnings {
        ctx.say(format!("warn  {warning}"));
    }
    for reminder in reminders {
        ctx.say(format!("note  {reminder}"));
    }
    ctx.say(
        "It is on the report page with every finished run. Call `100x-report` to open that page.",
    );
    ctx.say(closing_line_of(root, Some(entry), &ctx.global));
}

fn show(ctx: &mut Ctx<'_>, root: &Path) -> CmdResult {
    let run = read_run(root)?;
    if finished_marker(root).is_none() {
        return Err(Fail::new(
            "This run is not finished, so there is no final message to show. `100x finish --check` says what is left.",
        ));
    }
    let entry = report::with_path(&run, root);
    let checked = checks::validate_run(root, &ctx.global, Utc::now())?;
    send(
        ctx,
        root,
        &entry,
        &report::chat_summary(&entry, &ctx.global),
        &checked.warnings,
        &[],
    );
    Ok(0)
}

pub fn run_finish(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[("check", false), ("json", false), ("show", false)],
        false,
    )?;
    let root = require_root(&ctx.cwd, &ctx.global)?;
    let now = Utc::now();
    if parsed.flag("show") {
        if parsed.flag("check") || parsed.flag("json") {
            return Err(Fail::new(
                "--show prints the final message of a finished run again, and takes no other flag.",
            ));
        }
        return show(ctx, &root);
    }
    if parsed.flag("check") {
        let checked = checks::validate_run(&root, &ctx.global, now)?;
        let mut warnings = checked.warnings;
        if let Some(run) = &checked.run {
            warnings.extend(facts::padded_facts(run));
            if !checks::truthy(run.get("lineup")) {
                warnings.push(
                    "no lineup is written, so the closing line names only what 100x recorded and no split. Say who worked, in your own words and only as far as you know it, with `100x run set lineup \"<the models and the rough split>\"`."
                        .to_owned(),
                );
            }
        }
        for error in &checked.errors {
            ctx.say(format!("error {error}"));
        }
        for warning in &warnings {
            ctx.say(format!("warn  {warning}"));
        }
        if checked.errors.is_empty() {
            ctx.say("ready to finish");
            return Ok(0);
        }
        return Ok(1);
    }
    let finished = finish_run(&root, &ctx.global, now)?;
    if parsed.flag("json") {
        ctx.say(serde_json::to_string_pretty(&finished.entry).unwrap_or_default());
        return Ok(0);
    }
    send(
        ctx,
        &root,
        &finished.entry,
        &finished.summary,
        &finished.warnings,
        &finished.reminders,
    );
    Ok(0)
}

pub fn run_report(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(argv, &[("print", false)], false)?;
    let root = require_root(&ctx.cwd, &ctx.global)?;
    let run = read_run(&root)?;
    let run = if run.is_null() {
        Value::Object(Map::new())
    } else {
        run
    };
    let shape = list_problems(&run);
    if !shape.is_empty() {
        return Err(Fail::new(format!(
            "The report cannot be written yet. {}",
            shape.join(" ")
        )));
    }
    let text = report::build_report(&root, &ctx.global, &run);
    fs::write(state_file(&root, &["REPORT.md"]), &text)?;
    fs::write(
        state_file(&root, &["REPORT.html"]),
        report::html_for(&root, &ctx.global, &run),
    )?;
    if parsed.flag("print") {
        ctx.say(text);
    } else {
        ctx.say(format!(
            "wrote {} and {}",
            state_file(&root, &["REPORT.md"]).display(),
            state_file(&root, &["REPORT.html"]).display()
        ));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(text: &str) -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(temp.path().join(".100x")).expect("project");
        fs::write(temp.path().join(".100x/run.json"), text).expect("run");
        temp
    }

    #[test]
    fn report_rebuilds_from_partial_facts_and_escapes_the_page() {
        let temp =
            project(r#"{"title":"Glow <b>&</b>","moment":"Tap <script>alert(1)</script> once"}"#);
        let global = temp.path().join("global");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ctx = Ctx {
            cwd: temp.path().to_path_buf(),
            global: global.clone(),
            out: &mut out,
            err: &mut err,
        };
        let code = run_report(&mut ctx, &["--print".to_owned()]).expect("report");
        assert_eq!(code, 0);
        let text = String::from_utf8(out).expect("text");
        assert!(text.contains("Screen sizes: not run"), "{text}");
        let page = fs::read_to_string(temp.path().join(".100x/REPORT.html")).expect("page");
        assert!(page.starts_with("<!doctype html>"));
        assert!(page.contains("<title>Glow &lt;b&gt;&amp;&lt;/b&gt;. 100x report</title>"));
        assert!(page.contains("Tap &lt;script&gt;alert(1)&lt;/script&gt; once"));
        assert!(!page.contains("<script>alert(1)</script>"));
    }

    #[test]
    fn length_limits_and_counts_use_utf16_units_like_upstream() {
        let emoji = "😀";
        let run = json!({
            "title": emoji.repeat(36),
            "pitch": emoji.repeat(121),
            "verdictWhy": emoji.repeat(161),
            "moment": emoji.repeat(121),
            "tryFirst": [emoji.repeat(101)],
            "mustNotBreak": [{ "kind": "numbers", "summary": emoji.repeat(201) }],
        });
        let errors = checks::readable_facts(&run);
        for expected in [
            "title is 72 characters, 70 at most.",
            "pitch is 242 characters, 240 at most.",
            "verdictWhy is 322 characters, 320 at most.",
            "moment is 242 characters, 240 at most.",
            "tryFirst step 1 (202 characters) is over 200.",
            "the must-not-break summary for numbers is 402 characters, 400 at most.",
        ] {
            assert!(
                errors.iter().any(|error| error.starts_with(expected)),
                "{expected}: {errors:?}"
            );
        }
    }

    #[test]
    fn report_refuses_a_list_edited_into_the_wrong_shape() {
        let temp = project(r#"{"nextAsks":"one, two"}"#);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ctx = Ctx {
            cwd: temp.path().to_path_buf(),
            global: temp.path().join("global"),
            out: &mut out,
            err: &mut err,
        };
        let fail = run_report(&mut ctx, &[]).expect_err("refused");
        assert!(
            fail.message
                .starts_with("The report cannot be written yet. nextAsks is a list."),
            "{}",
            fail.message
        );
    }

    #[test]
    fn show_refuses_a_run_that_is_not_finished() {
        let temp = project(r#"{"title":"Glow"}"#);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ctx = Ctx {
            cwd: temp.path().to_path_buf(),
            global: temp.path().join("global"),
            out: &mut out,
            err: &mut err,
        };
        let fail = run_finish(&mut ctx, &["--show".to_owned()]).expect_err("refused");
        assert_eq!(
            fail.message,
            "This run is not finished, so there is no final message to show. `100x finish --check` says what is left."
        );
        assert!(out.is_empty());
    }

    #[test]
    fn refresh_rebuilds_only_the_page_of_a_readable_run() {
        let temp = project(r#"{"title":"Glow"}"#);
        let state = temp.path().join(".100x");
        fs::write(state.join("REPORT.html"), "old").expect("old page");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        refresh_report(temp.path(), &state).expect("refresh");
        let page = fs::read_to_string(state.join("REPORT.html")).expect("page");
        assert_ne!(page, "old");
        fs::write(state.join("run.json"), r#"{"nextAsks":"bad"}"#).expect("bad run");
        refresh_report(temp.path(), &state).expect("left alone");
        assert_eq!(
            fs::read_to_string(state.join("REPORT.html")).expect("page"),
            page
        );
    }
    #[test]
    fn a_run_without_a_matrix_records_null_even_when_an_old_one_is_present() {
        let temp = project(r#"{"title":"Glow"}"#);
        let old = json!({ "title": "Glow", "matrix": { "label": "old" } });
        let entry = checks::entry_for(temp.path(), &temp.path().join("global"), &old, Utc::now());
        assert_eq!(entry.get("matrix"), Some(&Value::Null));
    }

    #[test]
    fn a_judge_file_with_crlf_endings_shows_how_it_judged() {
        let temp = project(r#"{"title":"Glow"}"#);
        let pass = temp.path().join(".100x/loops/pass-1");
        fs::create_dir_all(&pass).expect("pass");
        fs::write(pass.join("ask.md"), "ask").expect("ask");
        fs::write(pass.join("answers.md"), "done").expect("answers");
        fs::write(
            pass.join("judge.md"),
            "Judged by: looking\r\nDrifting: no\r\nBetter: yes\r\n",
        )
        .expect("judge");
        let checked = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect("checked");
        assert!(
            checked
                .errors
                .iter()
                .all(|error| !error.contains("does not show how it judged")),
            "{:?}",
            checked.errors
        );
    }

    #[test]
    fn a_judge_file_with_a_bad_byte_shows_how_it_judged() {
        let temp = project(r#"{"title":"Glow"}"#);
        let pass = temp.path().join(".100x/loops/pass-1");
        fs::create_dir_all(&pass).expect("pass");
        fs::write(pass.join("ask.md"), "ask").expect("ask");
        fs::write(pass.join("answers.md"), "done").expect("answers");
        let mut judge = b"Judged by: running the tests\nDrifting: no\nBetter: yes\n".to_vec();
        judge.push(0xff);
        fs::write(pass.join("judge.md"), judge).expect("judge");
        let checked = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect("checked");
        assert!(
            checked
                .errors
                .iter()
                .all(|error| !error.contains("does not show how it judged")),
            "{:?}",
            checked.errors
        );
    }

    #[test]
    fn a_summary_without_a_kind_names_the_check_and_a_kind_placeholder_in_the_path() {
        let run = json!({ "mustNotBreak": [{ "summary": "x".repeat(401) }] });
        let errors = checks::readable_facts(&run);
        assert!(
            errors.iter().any(|error| error.starts_with(
                "the must-not-break summary for the check is 401 characters, 400 at most."
            )),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("leave the story to .100x/must-not-break/<kind>.txt")),
            "{errors:?}"
        );
    }

    #[test]
    fn a_negative_polish_count_is_never_cast_to_a_huge_number() {
        let temp = project(r#"{"title":"Glow","polishPasses":-1}"#);
        let checked = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect("checked");
        assert!(
            checked
                .errors
                .iter()
                .all(|error| !error.contains("18446744073709551615")),
            "{:?}",
            checked.errors
        );
    }

    #[test]
    fn a_broken_run_json_is_reported_as_broken_json_not_as_missing() {
        let temp = project("{broken");
        let error = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect_err("broken json");
        assert!(error.message.contains("Invalid JSON"), "{}", error.message);
        assert!(
            !error.message.contains("does not exist"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_missing_title_reads_untitled() {
        let temp = project(r#"{}"#);
        let report = report::build_report(temp.path(), &temp.path().join("global"), &json!({}));
        assert!(report.starts_with("# Untitled\n"), "{report}");
    }

    #[test]
    fn a_skipped_screen_reason_keeps_its_last_period_on_the_page() {
        let temp = project(r#"{"title":"Glow","verdict":"dud","matrixSkipped":"no screen."}"#);
        let page = report::html_for(
            temp.path(),
            &temp.path().join("global"),
            &json!({"title":"Glow","verdict":"dud","matrixSkipped":"no screen."}),
        );
        assert!(page.contains("Skipped, no screen."), "{page}");
    }

    #[test]
    fn a_long_row_cuts_at_the_space_the_way_upstream_counts_characters() {
        let temp = project(r#"{"title":"Glow","verdict":"dud"}"#);
        let note = format!("{} {} {}", "a".repeat(150), "b".repeat(69), "c".repeat(10));
        let run = json!({
            "title": "Glow",
            "verdict": "dud",
            "review": {"status": "unreviewed", "note": note},
        });
        let page = report::html_for(temp.path(), &temp.path().join("global"), &run);
        let summary = format!("<summary>{} {}", "a".repeat(150), "b".repeat(69));
        assert!(page.contains(&summary), "{page}");
    }

    #[test]
    fn work_hours_round_half_up_like_tofixed() {
        let temp = project(r#"{"title":"Glow"}"#);
        let run = json!({
            "title": "Glow",
            "work": {"minutes": 135, "totalMinutes": 135, "rounds": 1},
        });
        let report = report::build_report(temp.path(), &temp.path().join("global"), &run);
        assert!(report.contains("Work: 2.3 h"), "{report}");
    }
    #[test]
    fn a_polish_count_written_as_3_0_is_a_whole_number() {
        let temp = project(r#"{"title":"Glow","polishPasses":3.0}"#);
        let checked = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect("checked");
        assert!(
            checked
                .errors
                .iter()
                .any(|error| error.contains("run.json says 3 polish passes")),
            "{:?}",
            checked.errors
        );
        assert!(
            checked
                .errors
                .iter()
                .all(|error| !error.contains("must be a whole number")),
            "{:?}",
            checked.errors
        );

        let temp = project(r#"{"title":"Glow","mode":"mockup","polishPasses":3.0}"#);
        let checked = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect("checked");
        assert!(
            checked
                .errors
                .iter()
                .any(|error| error.contains("this run has polish passes (polishPasses 3)")),
            "{:?}",
            checked.errors
        );
    }

    #[test]
    fn the_report_shows_a_polish_count_written_as_3_0() {
        let temp = project(r#"{"title":"Glow","polishPasses":3.0}"#);
        let report = report::build_report(
            temp.path(),
            &temp.path().join("global"),
            &json!({ "title": "Glow", "polishPasses": 3.0 }),
        );
        assert!(report.contains("Polish passes: 3"), "{report}");
        assert!(!report.contains("Polish passes: 0"), "{report}");
    }

    #[test]
    fn a_null_watchdog_record_is_not_called_armed() {
        assert_eq!(watchdog_reminder("null"), WATCHDOG_RECORD);
        assert_eq!(watchdog_reminder("{broken"), WATCHDOG_RECORD);
        assert_eq!(
            watchdog_reminder(r#"{"scheduledTaskId":"task-1"}"#),
            "A watchdog is armed as task-1. Delete that scheduled task with your app's own tool, then run `100x watchdog clear`."
        );
    }

    #[test]
    fn a_watchdog_record_with_one_bad_byte_is_still_read() {
        let temp = tempfile::tempdir().expect("temp");
        let path = temp.path().join("watchdog.json");
        fs::write(&path, b"{\"scheduledTaskId\":\"a\xffb\"}").expect("record");
        let text = read_watchdog(&path).expect("read");
        assert_eq!(
            watchdog_reminder(&text),
            "A watchdog is armed as a\u{fffd}b. Delete that scheduled task with your app's own tool, then run `100x watchdog clear`."
        );
    }

    #[test]
    fn a_numeric_watchdog_task_id_is_named() {
        assert_eq!(
            watchdog_reminder(r#"{"scheduledTaskId":42}"#),
            "A watchdog is armed as 42. Delete that scheduled task with your app's own tool, then run `100x watchdog clear`."
        );
        assert_eq!(
            watchdog_reminder(r#"{"scheduledTaskId":0}"#),
            "A watchdog is armed. Delete that scheduled task with your app's own tool, then run `100x watchdog clear`."
        );
    }

    #[test]
    fn an_empty_lineup_warns_like_a_missing_one() {
        let temp = project(r#"{"title":"Glow","lineup":""}"#);
        let (_, out, _) = crate::cli::tests::run_in(
            temp.path(),
            &temp.path().join("global"),
            &["finish", "--check"],
        );
        assert!(out.contains("no lineup is written"), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn the_hero_extension_comes_from_the_file_not_the_name_typed() {
        let temp = project(r#"{"title":"Glow","hero":"shot.img"}"#);
        fs::write(temp.path().join("a.png"), "png").expect("hero");
        std::os::unix::fs::symlink("a.png", temp.path().join("shot.img")).expect("symlink");
        let run = json!({ "title": "Glow", "hero": "shot.img" });
        let entry = checks::entry_for(temp.path(), &temp.path().join("global"), &run, Utc::now());
        assert_eq!(entry["heroRel"], ".100x/hero.png");
        assert_eq!(checks::hero_rel(temp.path(), &run), ".100x/hero.png");
    }

    #[test]
    fn an_unremovable_finished_marker_stops_the_finish() {
        let temp = tempfile::tempdir().expect("tempdir");
        let marker = temp.path().join("finished.json");
        remove_finished_marker(&marker).expect("a missing marker is fine");
        fs::create_dir(&marker).expect("marker folder");
        assert!(remove_finished_marker(&marker).is_err());
    }

    #[test]
    fn an_existing_script_file_returns_before_the_package_json_check() {
        let temp = project(r#"{"title":"Glow"}"#);
        fs::write(temp.path().join("index.ts"), "").expect("script");
        fs::write(temp.path().join("server.js"), "").expect("script");
        assert_eq!(
            checks::run_cmd_problem(temp.path(), "bun run index.ts"),
            None
        );
        assert_eq!(
            checks::run_cmd_problem(temp.path(), "pnpm run server.js"),
            None
        );
    }

    #[test]
    fn a_broken_config_is_reported_instead_of_read_as_empty() {
        let temp = project(r#"{"title":"Glow"}"#);
        fs::write(temp.path().join(".100x/config.json"), "{broken").expect("config");
        let error = checks::validate_run(temp.path(), &temp.path().join("global"), Utc::now())
            .expect_err("broken config");
        assert!(error.message.contains("Invalid JSON"), "{}", error.message);
    }
}
