// Modified for Distill by Samuel Fajreldines, 2026.
//! A night of several briefs and the watchdog (upstream `lib/night.mjs`, `lib/watchdog.mjs`).

use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, Utc};

use crate::night::plan::{
    NextRequest, StartNight, block_project, describe_night, end_night, next_project, night_status,
    record_start, split_briefs, start_night,
};
use crate::night::watchdog::{clear, record, record_file, require_end, tick_prompt};
use crate::{CmdResult, Ctx, Fail, args, config, paths, project, solo};

pub mod plan;
pub mod watchdog;

pub const USAGE: &str = "
100x night start --until <when> --brief \"<text>\" [--brief \"<text>\" ...] [--mockup \"<text>\" ...] [--file <briefs>] [--parallel N] [--fill] [--base <dir>]
100x night next [--retry <slug>] [--json]
100x night record <slug> <taskId>
100x night block <slug> <reason>
100x night status [--json]
100x night end

The plan for a night of several briefs. start makes one folder per brief with the brief inside and keeps the wake time.
next prints the child to start now, with the model from the overnight setting, or says why nothing starts. record notes that
a child began. status reads each folder, so a finished prototype shows as finished even if the notes missed it.
A file holds several briefs separated by a line with only ---. --mockup is a brief the owner wants as a mockup: its child calls the 100x-mockup skill, keeps a short clock and has no judge. No word inside a brief makes it one. --until is 07:00, 7am, +8h and the like. At most subagents.atOnce run at once (1 by default, the owner's max N subagents), unless --parallel says fewer.
--fill makes every child use all the time to the wake time, so all briefs must start at once (--parallel at least the number of briefs).
No new child starts in the last 60 minutes. A child that died is retried once with --retry, then blocked.
";

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[
            ("until", true),
            ("brief", true),
            ("mockup", true),
            ("file", true),
            ("parallel", true),
            ("base", true),
            ("fill", false),
            ("retry", true),
            ("json", false),
        ],
        true,
    )?;
    let (action, rest) = match parsed.positionals.split_first() {
        Some((action, rest)) => (action.as_str(), rest),
        None => ("status", &[][..]),
    };
    let out = |ctx: &mut Ctx<'_>, data: &serde_json::Value, text: &str| {
        if parsed.flag("json") {
            ctx.say(
                serde_json::to_string_pretty(data).map_err(|error| Fail::new(error.to_string()))?,
            );
        } else {
            ctx.say(text);
        }
        Ok(0)
    };
    // A night hands each brief to a child. A solo run hands nothing to anyone, so it cannot plan or feed one from its own folder.
    if (action == "start" || action == "next")
        && let Some(root) = paths::find_project_root(&ctx.cwd, &ctx.global)
    {
        solo::refuse_when_solo(&root, "a child for a night")?;
    }
    let now = Utc::now();
    if action == "start" {
        let Some(until) = parsed.value("until").filter(|until| !until.is_empty()) else {
            return Err(Fail::new(
                "Say when you wake up with --until, for example --until 07:00.",
            ));
        };
        let mut briefs: Vec<String> = parsed.values("brief").to_vec();
        if let Some(file) = parsed.value("file").filter(|file| !file.is_empty()) {
            let bytes = std::fs::read(file)?;
            briefs.extend(split_briefs(&String::from_utf8_lossy(&bytes)));
        }
        let effective = config::load(&ctx.cwd, &ctx.global)?.effective;
        let at_once = effective
            .get("subagents")
            .and_then(|subagents| subagents.get("atOnce"))
            .and_then(serde_json::Value::as_i64);
        let local = now.with_timezone(&Local);
        let stamp = format!("{:04}{:02}{:02}", local.year(), local.month(), local.day());
        let base = match parsed.value("base") {
            Some(base) => resolve(&ctx.cwd, base),
            None => ctx.cwd.join(format!("night-{stamp}")),
        };
        let parallel = match parsed.value("parallel").filter(|text| !text.is_empty()) {
            Some(text) => text.trim().parse::<f64>().unwrap_or(f64::NAN),
            None => at_once.unwrap_or(2) as f64,
        };
        let plan = start_night(
            &ctx.global,
            StartNight {
                briefs,
                mockups: parsed.values("mockup").to_vec(),
                until: until.to_owned(),
                parallel,
                at_once,
                base,
                fill: parsed.flag("fill"),
                now,
            },
        )?;
        let status = night_status(&ctx.global, None, now)?;
        let moved: Vec<String> = plan
            .get("projects")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|project| {
                let existed = project.get("existed")?.as_str()?;
                let slug = project.get("slug")?.as_str()?;
                Some(format!(
                    "{existed} already has files in it, so this brief builds in {slug}. Nothing there was touched."
                ))
            })
            .collect();
        let moved = if moved.is_empty() {
            String::new()
        } else {
            format!("{}\n", moved.join("\n"))
        };
        let base = plan
            .get("base")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let text = format!(
            "{}\n{moved}Folders are under {base}. Next: `100x night next --json`.",
            describe_night(&status)
        );
        return out(ctx, &plan, &text);
    }
    if action == "next" {
        let effective = config::load(&ctx.cwd, &ctx.global)?.effective;
        let next = next_project(
            &ctx.global,
            &effective,
            NextRequest {
                retry: parsed.value("retry").filter(|retry| !retry.is_empty()),
                id: None,
                now,
            },
        )?;
        let text = match next.get("none").and_then(serde_json::Value::as_str) {
            Some(none) => format!("Nothing to start. {none}."),
            None => {
                let slug = next
                    .get("slug")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let attempt = next
                    .get("attempt")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                let route = next
                    .get("startInCursor")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let task = next.get("delegateTask").cloned().unwrap_or_default();
                format!(
                    "Start {slug}, attempt {attempt}. Pass the delegateTask object to your app's subagent tool. {route} Then run `100x night record {slug} <taskId>`.\n{}",
                    serde_json::to_string_pretty(&task).unwrap_or_default()
                )
            }
        };
        return out(ctx, &next, &text);
    }
    if action == "record" {
        if rest.len() < 2 {
            return Err(Fail::new("Usage: 100x night record <slug> <taskId>"));
        }
        let project = record_start(&ctx.global, &rest[0], &rest[1], None, now)?;
        let attempts = project
            .get("attempts")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let text = format!("Recorded. {} is running, attempt {attempts}.", rest[0]);
        return out(ctx, &project, &text);
    }
    if action == "block" {
        if rest.len() < 2 {
            return Err(Fail::new("Usage: 100x night block <slug> <reason>"));
        }
        let note = rest[1..].join(" ");
        let project = block_project(&ctx.global, &rest[0], &note, None)?;
        let text = format!("Blocked {}. {note}", rest[0]);
        return out(ctx, &project, &text);
    }
    if action == "end" {
        let status = end_night(&ctx.global, None)?;
        let text = describe_night(&status);
        return out(ctx, &status, &text);
    }
    if action == "status" {
        let status = night_status(&ctx.global, None, now)?;
        let text = describe_night(&status);
        return out(ctx, &status, &text);
    }
    Err(Fail::new(format!(
        "Unknown night command \"{action}\". Use start, next, record, block, status or end."
    )))
}

pub(crate) fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    let mut out = if path.is_absolute() {
        PathBuf::new()
    } else {
        cwd.to_path_buf()
    };
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub const WATCHDOG_USAGE: &str = "
100x watchdog prompt                         the text the scheduled message posts into the thread
100x watchdog record <taskId> [--minutes N]  remember the id of the scheduled task your app made
100x watchdog clear                          forget it after you deleted the scheduled task

In Distill the agent makes a scheduled task with the `scheduler_create` tool that posts `100x watchdog prompt` into this
thread every `watchdog.intervalMinutes` minutes (watchdog.mode schedule, the default). The agent ignores the message while
working and resumes from .100x/STATE.md when a turn ended on a failure. The watchdog is deleted when the run finishes.

A scheduled task outlives this command, so `prompt` and `record` refuse unless the owner chose an end time: a running clock
(`100x clock set`) or a night that has not ended (`100x night start --until`). Both name that end in the text and in
.100x/watchdog.json, and the tick tells the agent to delete the task after it. `watchdog.mode off` refuses them too.
";

pub fn run_watchdog(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(argv, &[("minutes", true)], true)?;
    let sub = parsed.positionals.first().map(String::as_str);
    let arg = parsed
        .positionals
        .get(1)
        .map(String::as_str)
        .filter(|arg| !arg.is_empty());
    let root = project::require_root(&ctx.cwd, &ctx.global)?;
    let effective = config::load(&ctx.cwd, &ctx.global)?.effective;
    let number = |name: &str, fallback: f64| -> Result<f64, Fail> {
        let Some(text) = parsed.value(name) else {
            return Ok(fallback);
        };
        let number = text.trim().parse::<f64>().unwrap_or(f64::NAN);
        if !number.is_finite() || number < 1.0 {
            return Err(Fail::new(format!("--{name} needs a positive number.")));
        }
        Ok(number)
    };
    let now = Utc::now();
    match sub {
        Some("prompt") => {
            let end = require_end(&root, &ctx.global, &effective, now)?;
            ctx.say(tick_prompt(&root, Some(&end)));
            Ok(0)
        }
        Some("record") => {
            let Some(arg) = arg else {
                return Err(Fail::new(
                    "record needs the id of the scheduled task your app made.",
                ));
            };
            let fallback = effective
                .get("watchdog")
                .and_then(|watchdog| watchdog.get("intervalMinutes"))
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(20.0);
            let minutes = number("minutes", fallback)?;
            let end = require_end(&root, &ctx.global, &effective, now)?;
            record(&root, arg, minutes, &end, now)?;
            ctx.say(format!(
                "recorded {arg} in {}. It ends at {}, set by {}. Delete the scheduled task then, or at finish.",
                record_file(&root).display(),
                end.until,
                end.source
            ));
            Ok(0)
        }
        Some("clear") => {
            ctx.say(if clear(&root) {
                "watchdog record removed. Confirm the scheduled task is deleted."
            } else {
                "no watchdog was recorded"
            });
            Ok(0)
        }
        _ => Err(Fail::new("Usage: 100x watchdog prompt|record <id>|clear")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_in(cwd: &Path, global: &Path, argv: &[&str]) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let result = {
            let mut ctx = Ctx {
                cwd: cwd.to_path_buf(),
                global: global.to_path_buf(),
                out: &mut out,
                err: &mut err,
            };
            run(&mut ctx, &argv)
        };
        let code = match result {
            Ok(code) => code,
            Err(fail) => {
                use std::io::Write;
                let _ = writeln!(err, "{}", fail.message);
                fail.code
            }
        };
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    #[test]
    fn start_then_status_reads_the_plan_and_next_refuses_an_unknown_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let global = temp.path().join("global");
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        let (code, out, err) = run_in(
            &root,
            &global,
            &[
                "start",
                "--until",
                "+8h",
                "--brief",
                "A tiny budget tracker",
                "--base",
                "folders",
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("Folders are under"));
        assert!(out.contains("1 waiting"));
        let (code, out, _) = run_in(&root, &global, &["status", "--json"]);
        assert_eq!(code, 0);
        assert!(out.contains("\"slug\": \"tiny-budget-tracker\""));
        let (code, _, err) = run_in(&root, &global, &["sleep"]);
        assert_ne!(code, 0);
        assert!(err.contains("Unknown night command \"sleep\""));
        let (code, _, err) = run_in(&root, &global, &["start", "--brief", "x"]);
        assert_ne!(code, 0);
        assert!(err.contains("--until"));
    }

    #[test]
    fn a_brief_file_with_a_byte_that_is_not_utf8_is_still_read() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let global = temp.path().join("global");
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        let file = temp.path().join("briefs.md");
        std::fs::write(&file, b"A tiny budget tracker\xff\n---\nSecond idea\n").expect("briefs");
        let (code, out, err) = run_in(
            &root,
            &global,
            &[
                "start",
                "--until",
                "+8h",
                "--file",
                file.to_str().expect("path"),
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("2 waiting"), "{out}");
    }

    #[test]
    fn the_next_text_names_the_subagent_tool_then_the_record_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let global = temp.path().join("global");
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        run_in(
            &root,
            &global,
            &[
                "start",
                "--until",
                "+8h",
                "--brief",
                "A tiny budget tracker",
            ],
        );
        let (code, out, err) = run_in(&root, &global, &["next"]);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("Pass the delegateTask object to your app's subagent tool."));
        assert!(out.contains("`spawn_subagent`"));
        assert!(out.contains("`subagent_type: \"general-purpose\"`"));
        assert!(out.contains("`background: true`"));
        assert!(out.contains("Then run `100x night record tiny-budget-tracker <taskId>`."));
    }

    #[test]
    fn watchdog_record_refuses_an_empty_task_id_before_looking_for_an_end() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let global = temp.path().join("global");
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        let (code, _, err) = crate::cli::tests::run_in(&root, &global, &["watchdog", "record", ""]);
        assert_ne!(code, 0);
        assert!(err.contains("record needs the id"), "{err}");
    }

    #[test]
    fn a_base_folder_is_normalized_like_path_resolve() {
        let cwd = Path::new("/work/project");
        assert_eq!(resolve(cwd, "n"), PathBuf::from("/work/project/n"));
        assert_eq!(resolve(cwd, "./n"), PathBuf::from("/work/project/n"));
        assert_eq!(resolve(cwd, "n/"), PathBuf::from("/work/project/n"));
        assert_eq!(resolve(cwd, "../n"), PathBuf::from("/work/n"));
        assert_eq!(resolve(cwd, "a/../n"), PathBuf::from("/work/project/n"));
        assert_eq!(resolve(cwd, "/other/./n/"), PathBuf::from("/other/n"));
    }
}
