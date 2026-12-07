// Modified for Distill by Samuel Fajreldines, 2026.
//! Judge rounds, the brief and the triage (upstream `lib/review.mjs`, `lib/rounds.mjs`).

use crate::{CmdResult, Ctx};

pub mod delegate;
pub mod models;
pub mod provenance;
pub mod rounds;
pub mod runner;
pub mod spend;
pub mod trust;

pub const LOOP_MINUTES: i64 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopInfo {
    pub name: String,
    pub ask: std::path::PathBuf,
    pub findings: std::path::PathBuf,
    pub answers: std::path::PathBuf,
}

pub fn loop_dir(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    crate::project::state_file(root, &["loops", name])
}

/// A loop name is one short word with hyphens, and it needs an ask file before a judge starts.
pub fn check_loop_name(root: &std::path::Path, name: &str) -> Result<LoopInfo, crate::Fail> {
    let valid = !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(crate::Fail::new(format!(
            "A loop name is one short word with hyphens, for example pass-1 or round-2. Got \"{name}\"."
        )));
    }
    let dir = loop_dir(root, name);
    let info = LoopInfo {
        name: name.to_owned(),
        ask: dir.join("ask.md"),
        findings: dir.join("judge.md"),
        answers: dir.join("answers.md"),
    };
    if !info.ask.exists() {
        return Err(crate::Fail::new(format!(
            "No ask file for loop {name}. Write {} first: what this loop tried to do, the moment, the before and after screenshots or numbers, and what changed.",
            info.ask.display()
        )));
    }
    Ok(info)
}

pub fn loop_task(root: &std::path::Path, name: &str) -> String {
    let dir = loop_dir(root, name);
    let ask = dir.join("ask.md");
    let findings = dir.join("judge.md");
    [
        format!("You are the independent judge of one loop of work that another AI model just did. Loop {name}. The builder thinks it went well. Your job is to stop it drifting into bad ideas."),
        trust::JUDGE_TASK_TRUST.to_owned(),
        "Question: is this ready to ship? Be brutal. Do not soften, balance or praise to be polite. A free, open-source or MIT-licensed product is shipped to its users. Never count the lack of a price, payments or a sales route against it unless the asks name one.".to_owned(),
        format!("Project folder. {}", root.display()),
        format!("1. Read {} in full. It says what this loop tried to do, how to run the product, and where the before and after proof is.", ask.display()),
        "2. Decide how this loop must be judged, from what it changed. Say your choice on the first line of your findings: \"Judged by: looking\" for work a user sees or feels, \"Judged by: running\" for flows and behavior, \"Judged by: numbers\" for math, speed and data, \"Judged by: words\" for text. A loop can need two. Judge that way, not the way that is easiest for you.".to_owned(),
        "3. When the product has a screen, judge with your eyes. Open the before and after contact sheets first, then open the single full-size screenshots: the smallest phone, the landscape phone and the widest desktop, before and after. Look at what a user sees: layout, order, art, spacing, text fitting its box, anything cut off or blurry. Counts are hints only, they are not looking. Never judge a screen from its code: do not read source files for a visual loop.".to_owned(),
        "4. Run it end to end. Start the product with the run command in the ask, do the main flow the ask names, and look at each state you reach. If the ask gives no run command or no flow for a product with a screen, that is a blocker finding: the loop cannot be judged from files alone.".to_owned(),
        "5. When the loop is not visual, judge by doing: run the checks or the flow yourself, with your own inputs, and write the numbers you got. Do not repeat the builder's numbers back.".to_owned(),
        "6. If you cannot see images at all, say so as the first finding with severity blocker, and write \"Better: no\". A visual loop judged blind does not count, and the builder must start a judge that can see.".to_owned(),
        format!("7. Write your findings to {}. That is the only file you may create or change, apart from screenshots under {}. Short: each finding one or two lines, with a severity word (blocker, major, minor, nit), and what you saw, not what you read.", findings.display(), dir.display()),
        "8. End the file with exactly these two lines: \"Drifting: yes\" or \"Drifting: no\", then \"Better: yes\" or \"Better: no\". Drifting means the work is moving away from the moment or into a bad idea, even if each single change looks fine.".to_owned(),
        format!("9. You have {LOOP_MINUTES} minutes. Write a first version within 5 minutes and keep it current. Never play sound. Do not edit source, install, commit or start other agents."),
        "10. When done, reply with the Judged by line, the finding counts, the Drifting and Better lines, and the findings path.".to_owned(),
    ]
    .join("\n")
}

pub struct TaskPlan {
    pub slot: i64,
    pub total: i64,
    pub lens: &'static str,
}

pub fn review_task(root: &std::path::Path, plan: TaskPlan) -> String {
    [
        format!(
            "You are the independent judge of a prototype that another AI model built. Round {} of {}, {}.",
            plan.slot,
            plan.total,
            rounds::lens_name(plan.lens)
        ),
        trust::JUDGE_TASK_TRUST.to_owned(),
        format!("Project folder. {}", root.display()),
        format!("1. Read {} in full and follow it exactly.", rounds::brief_file(root).display()),
        format!("2. Write your findings to {}. That is the only file you may create or change, apart from screenshots under {}.", rounds::findings_file(root).display(), rounds::review_dir(root).display()),
        "3. When done, reply with the count of findings per severity, the Ready to ship line, and the findings path.".to_owned(),
    ]
    .join("\n")
}

pub const BRIEF_USAGE: &str = "";

pub fn run_brief(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("brief")
}

pub const REVIEW_CALL_USAGE: &str = "";

pub fn run_review_call(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("review-call")
}

pub const REVIEW_RUN_USAGE: &str = "
100x review-run [--fallback] [--loop <name>] [--json]
100x review-run --status [--json]
100x review-run --stop

Starts the judge as a shell command, for any agent app that has a command line. The command is review.command in your
global config. It reads its settings from environment variables, so no model name or task text sits in shell quoting.

  X100_MODEL    X100_PROVIDER    X100_EFFORT   (effort or reasoning_effort, whichever the model has)
  X100_OPT_<ID> every other option, for example X100_OPT_CONTEXTWINDOW
  X100_TASK     the instruction for the judge       X100_BRIEF   the brief file     X100_FINDINGS   where it writes findings
  X100_ROOT     the project folder, also the working directory

The command starts in the background and the call returns at once, because a tool call that waits gives up after about a
minute. Wait in your own turn, then look at the findings file. --status says running, exited with its code, or died.
--stop ends it, for example at the deadline. --fallback runs the same command with the backup judge's model and options.
Output goes to .100x/review/run.log. macOS and Linux, or WSL on Windows.
";

pub fn run_review_run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(
        argv,
        &[
            ("status", false),
            ("stop", false),
            ("fallback", false),
            ("json", false),
            ("loop", true),
        ],
        false,
    )?;
    let root = crate::project::require_root(&ctx.cwd, &ctx.global)?;
    let now = chrono::Utc::now();
    let out = if parsed.flag("stop") {
        runner::stop_review(&root, now)?
    } else if parsed.flag("status") {
        runner::review_status(&root, now)
    } else {
        let loaded = crate::config::load(&root, &ctx.global)?;
        runner::start_review(
            &root,
            &loaded.effective,
            parsed.flag("fallback"),
            parsed.value("loop"),
            now,
        )?
    };
    if parsed.flag("json") {
        ctx.say(serde_json::to_string_pretty(&out).unwrap_or_default());
        return Ok(0);
    }
    if parsed.flag("stop") || parsed.flag("status") {
        if out.get("state").and_then(serde_json::Value::as_str) == Some("none") {
            ctx.say("No judge has been started in this project.");
            return Ok(0);
        }
        let state = out
            .get("state")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let code = out
            .get("code")
            .and_then(serde_json::Value::as_i64)
            .map_or(String::new(), |code| format!(" with code {code}"));
        let model = out
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|model| !model.is_empty())
            .unwrap_or("its own model");
        let minutes = out
            .get("minutes")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let bytes = out
            .get("findingsBytes")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let note = out
            .get("note")
            .and_then(serde_json::Value::as_str)
            .map(|note| format!(" {note}."))
            .unwrap_or_default();
        ctx.say(format!(
            "Judge {state}{code}. {model}, started {minutes} minutes ago, findings file {bytes} bytes.{note}"
        ));
        return Ok(0);
    }
    let model = out
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|model| !model.is_empty())
        .unwrap_or("the command picks its own model");
    ctx.say(format!(
        "Judge started in the background. pid {}, {model}.",
        out.get("pid")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    ));
    ctx.say(format!(
        "findings {}",
        out.get("findings")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    ));
    ctx.say(format!(
        "log      {}",
        out.get("log")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    ));
    ctx.say("Wait in your own turn, then read the findings file. `100x review-run --status` says when it has ended.");
    Ok(0)
}

pub const REVIEW_VERIFY_USAGE: &str = "
100x review-verify [--requested <model>] [--task-has <text>] [--hours <n>] [--json]
100x review-verify --list [--hours <n>] [--json]
100x review-verify --setup

Says which model Distill really ran for the judge you just started, from its own record in .100x/helpers.jsonl. The helper and the
agent can write any model name in a note, and an app can run a different model than the one it was asked for.
Run it right after a judge starts. ok means the model asked for is the model that ran. mismatch means another model ran, so the
round was not a review by the model you chose, and it exits 1. unknown means the record cannot say, and it exits 0.
--requested  The model you asked for. Default is the judge in config (review.model).
--task-has   Pick the latest helper whose task text holds this. Default is this project's folder, which every judge task names.
--hours      How far back to read. Default 24.
--list       Show the helpers in the record, newest last.
--setup      Prints that Distill records helpers itself and nothing needs setting up.
";

pub fn run_review_verify(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(
        argv,
        &[
            ("requested", true),
            ("task-has", true),
            ("hours", true),
            ("list", false),
            ("setup", false),
            ("json", false),
        ],
        false,
    )?;
    if parsed.flag("setup") {
        ctx.say("Distill records the helpers it starts itself, in .100x/helpers.jsonl. Nothing needs setting up.");
        return Ok(0);
    }
    let hours = match parsed.value("hours") {
        None => 24.0,
        Some(text) => {
            let hours = text
                .parse::<f64>()
                .ok()
                .filter(|hours| hours.is_finite() && *hours > 0.0);
            hours.ok_or_else(|| {
                crate::Fail::new(format!("--hours takes a number above 0. Got \"{text}\"."))
            })?
        }
    };
    let root =
        crate::paths::find_project_root(&ctx.cwd, &ctx.global).unwrap_or_else(|| ctx.cwd.clone());
    let helpers = provenance::recent_helpers(&root, hours, chrono::Utc::now());
    if parsed.flag("list") {
        if parsed.flag("json") {
            let rows: Vec<serde_json::Value> = helpers
                .iter()
                .map(|helper| {
                    serde_json::json!({
                        "at": helper.at,
                        "id": helper.id,
                        "model": helper.model,
                        "type": helper.kind,
                    })
                })
                .collect();
            ctx.say(serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".to_owned()));
            return Ok(0);
        }
        if helpers.is_empty() {
            ctx.say("The record holds no helper start. Distill records each helper it starts in .100x/helpers.jsonl.");
            return Ok(0);
        }
        for helper in &helpers {
            ctx.say(format!(
                "{}  {:<26} {}  {}",
                helper.at.as_deref().unwrap_or(""),
                helper.model.as_deref().unwrap_or(""),
                helper.id,
                helper
                    .task
                    .chars()
                    .take(60)
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        return Ok(0);
    }
    let loaded = crate::config::load(&root, &ctx.global)?;
    let requested = match parsed.value("requested") {
        Some(requested) if !requested.trim().is_empty() => requested.to_owned(),
        _ => loaded
            .effective
            .get("review")
            .and_then(|review| review.get("model"))
            .and_then(serde_json::Value::as_str)
            .filter(|model| !model.is_empty())
            .ok_or_else(|| crate::Fail::new("Say which model you asked for with --requested <model>. There is no judge model in config to default to."))?
            .to_owned(),
    };
    let task_has = parsed
        .value("task-has")
        .map(str::to_owned)
        .unwrap_or_else(|| root.display().to_string());
    let result = provenance::verify_helper(&helpers, &requested, Some(&task_has));
    if parsed.flag("json") {
        let mut out = serde_json::Map::new();
        out.insert(
            "status".to_owned(),
            serde_json::Value::String(result.status.clone()),
        );
        out.insert(
            "requested".to_owned(),
            serde_json::Value::String(result.requested.clone()),
        );
        if let Some(ran) = &result.ran {
            out.insert("ran".to_owned(), serde_json::Value::String(ran.clone()));
        }
        if let Some(id) = &result.id {
            out.insert("id".to_owned(), serde_json::Value::String(id.clone()));
        }
        if let Some(at) = &result.started_at {
            out.insert(
                "startedAt".to_owned(),
                serde_json::Value::String(at.clone()),
            );
        }
        if let Some(why) = &result.why {
            out.insert("why".to_owned(), serde_json::Value::String(why.clone()));
        }
        ctx.say(serde_json::to_string_pretty(&serde_json::Value::Object(out)).unwrap_or_default());
    } else {
        let when = result
            .started_at
            .as_deref()
            .map(|at| format!(" started {at}"))
            .unwrap_or_default();
        let self_review = if result.self_review {
            ", self-review"
        } else {
            ""
        };
        match result.status.as_str() {
            "ok" => ctx.say(format!(
                "ok. The app ran {}, the model you asked for ({requested}){self_review}. Helper {},{when}.",
                result.ran.as_deref().unwrap_or(""),
                result.id.as_deref().unwrap_or("")
            )),
            "mismatch" => {
                ctx.say(format!(
                    "mismatch. You asked for {requested}. The app ran {}{self_review}. Helper {},{when}.",
                    result.ran.as_deref().unwrap_or(""),
                    result.id.as_deref().unwrap_or("")
                ));
                ctx.say(format!(
                    "That round was not a review by {requested}, and the model that ran is not the one the owner chose. Start the judge another way (a review.command, or an app that honors the model), or say in the review note that {} ran it. Do not write {requested} as the model.",
                    result.ran.as_deref().unwrap_or("")
                ));
            }
            _ => {
                ctx.say(format!(
                    "unknown. {}. The model is not checked, so write in the review note that the model was not verified by the app.",
                    result.why.as_deref().unwrap_or("the record cannot say")
                ));
                if helpers.is_empty() {
                    ctx.say("Distill records a helper only when its own harness starts it, in .100x/helpers.jsonl.");
                }
            }
        }
    }
    Ok(if result.status == "mismatch" { 1 } else { 0 })
}

pub const TRIAGE_USAGE: &str = "";

pub fn run_triage(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    crate::cli::pending("triage")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use crate::cli::tests::run_in;

    #[test]
    fn review_verify_reads_distill_lines_and_exits_one_on_a_mismatch() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x")).expect("state");
        let root = project.path().display().to_string();
        let line = json!({
            "at": "2026-12-07T10:00:00.000Z",
            "agentId": "a1",
            "type": "x100-judge",
            "model": "ran-model",
            "requested": "asked-model",
            "builder": "other-model",
            "task": format!("judge {root}"),
            "status": "finished",
            "seconds": 12,
            "source": "distill"
        });
        fs::write(
            project.path().join(".100x/helpers.jsonl"),
            format!("{line}\n"),
        )
        .expect("ledger");
        let (code, out, _) = run_in(
            project.path(),
            global.path(),
            &[
                "review-verify",
                "--requested",
                "ran-model",
                "--hours",
                "100000",
            ],
        );
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("ok. The app ran ran-model"));
        let (code, out, _) = run_in(
            project.path(),
            global.path(),
            &[
                "review-verify",
                "--requested",
                "asked-model",
                "--hours",
                "100000",
            ],
        );
        assert_eq!(code, 1);
        assert!(out.contains("mismatch. You asked for asked-model. The app ran ran-model."));
    }

    #[test]
    fn review_verify_setup_says_distill_records_its_own_helpers() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        let (code, out, _) = run_in(project.path(), global.path(), &["review-verify", "--setup"]);
        assert_eq!(code, 0);
        assert!(out.contains("Distill records the helpers it starts itself"));
        assert!(out.contains("Nothing needs setting up"));
    }
}
