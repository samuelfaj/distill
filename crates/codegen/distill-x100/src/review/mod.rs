// Modified for Distill by Samuel Fajreldines, 2026.
//! Judge rounds, the brief and the triage (upstream `lib/review.mjs`, `lib/rounds.mjs`).

use crate::{CmdResult, Ctx};

pub mod brief;
pub mod core;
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

pub const BRIEF_USAGE: &str = "
100x brief [--print] [--out <file>]

Builds the self-contained brief for the next round of the second-model review from the project's own files. The question
is \"is this ready to ship, be brutal\". Round by round the lens moves from the code and how it
behaves, to the UI and UX, to the ship test. review.rounds sets how many (5 by default). A clean round skips the rest of its
lens. Later briefs carry the earlier findings with the builder's answers, so the judge checks them instead of trusting them.
With review.grind on (the 100x-grind skill sets it) a ship test is planned after the usual rounds for as long as no judge has green lit the work.
Default output is .100x/review/brief.md. A finished round is archived under .100x/review/round-N/ and its files are cleared.
--print and --out write the brief for the round now open and change nothing else.
";

pub fn run_brief(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(argv, &[("print", false), ("out", true)], false)?;
    let root = crate::project::require_root(&ctx.cwd, &ctx.global)?;
    let loaded = crate::config::load(&root, &ctx.global)?;
    let config = &loaded.effective;
    let now = chrono::Utc::now();
    if parsed.flag("print") || parsed.value("out").is_some_and(|out| !out.is_empty()) {
        let text = brief::build_brief(&root, &ctx.global, config, None, now);
        if parsed.flag("print") {
            ctx.print(text);
            return Ok(0);
        }
        let out = parsed.value("out").unwrap_or_default();
        let file = crate::night::resolve(&ctx.cwd, out);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&file, &text)?;
        ctx.say(format!(
            "brief {} ({} lines)",
            file.display(),
            text.split('\n').count()
        ));
        return Ok(0);
    }
    let review = config
        .get("review")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let total = rounds::planned_rounds(&root, &review);
    let round = rounds::start_round(&root, total)?;
    if round.done {
        let entries = rounds::read_state(&root).entries;
        let words = if review.get("grind").and_then(serde_json::Value::as_bool) == Some(true) {
            rounds::grind_words(&rounds::grind_verdict(&entries))
        } else {
            None
        };
        ctx.say(match words {
            Some(words) => format!("{words} {} rounds held. Run `100x finish`.", round.held),
            None => format!(
                "All rounds are done, {} of {total} held. Run `100x finish`.",
                round.held
            ),
        });
        return Ok(0);
    }
    let (Some(slot), Some(lens)) = (round.slot, round.lens) else {
        return Err(crate::Fail::new("The next round could not be planned."));
    };
    let text = brief::build_brief(
        &root,
        &ctx.global,
        config,
        Some(brief::BriefRound { slot, total, lens }),
        now,
    );
    let file = rounds::brief_file(&root);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&file, &text)?;
    ctx.say(format!(
        "Round {slot} of {total}, {}{}.",
        rounds::lens_name(lens),
        if round.fresh { "" } else { ", still open" }
    ));
    ctx.say(format!(
        "brief {} ({} lines)",
        file.display(),
        text.split('\n').count()
    ));
    Ok(0)
}

pub const REVIEW_CALL_USAGE: &str = "
100x review-call [--json] [--loop <name>]

Says how to start the judge, from your config. Run `100x brief` first.
With --loop <name> it starts the small judge for one loop (a polish pass, a fill round). That loop needs its ask file at
.100x/loops/<name>/ask.md first: what the loop tried to do, the moment, the before and after proof, and what changed.
via command  the judge is a shell command. Run `100x review-run`, which starts it in the background.
via harness  the judge starts through your agent app's own subagent tool. With --json the object under delegateTask holds
             the arguments, for example a subagent tool that takes a target takes it unchanged.
via none     no judge is chosen yet. Call 100x-setup, or choose a model from a different vendor than your own that this app can start.
Either way the call returns at once. A tool call that waits for a review of this size gives up after about a minute while
the judge keeps working, so the agent waits as the app allows and stops at deadlineMinutes. That is review.timeoutMinutes, or less
when a clock is running. With fewer than 15 minutes left on the clock the output says there is no room for a judge (noRoom in --json).
When review is off in config the output says so and the run must be marked unreviewed with that reason.
When the judge is the model that builds, the output says so and --json carries selfReview: true. Its look is a self-review, and the review note says that.
In a solo run (run.json says mode solo) no judge starts, whatever the settings say. The output names the brief and the findings file, and with --loop it
prints the steps for judging the loop yourself. --json carries solo: true and via self.
";

const DISTILL_PICKS: &str = "Distill picks the judge: [subagents.models] x100-judge, else code-reviewer, else this chat's model (a self-review).";

fn call_text<'a>(call: &'a serde_json::Value, key: &str) -> &'a str {
    call.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
}

fn call_number(call: &serde_json::Value, key: &str) -> i64 {
    call.get(key)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
}

fn model_name(call: &serde_json::Value) -> String {
    let model = if call_text(call, "via") == "command" {
        call_text(call, "model")
    } else {
        call.get("delegateTask")
            .and_then(|task| task.get("target"))
            .and_then(|target| target.get("model"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    if model.is_empty() {
        "the command picks its own model".to_owned()
    } else {
        model.to_owned()
    }
}

fn options_text(call: &serde_json::Value) -> String {
    call.get("delegateTask")
        .and_then(|task| task.get("target"))
        .and_then(|target| target.get("options"))
        .and_then(serde_json::Value::as_object)
        .map(|options| {
            options
                .iter()
                .map(|(key, value)| format!("{key} {}", runner::option_text(value)))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn provider_text(call: &serde_json::Value) -> String {
    call.get("delegateTask")
        .and_then(|task| task.get("target"))
        .and_then(|target| target.get("providerInstanceId"))
        .and_then(serde_json::Value::as_str)
        .map(|provider| format!(" via {provider}"))
        .unwrap_or_default()
}

fn self_review_line(call: &serde_json::Value, model: &str) -> Option<String> {
    (call.get("selfReview").and_then(serde_json::Value::as_bool) == Some(true)).then(|| {
        let model = if model.is_empty() {
            String::new()
        } else {
            format!(" ({model})")
        };
        format!("The judge is the model that builds{model}, so its look is a self-review and shares the builder's blind spots. Call 100x-setup and give the judge another model, or say in the review note that it was a self-review")
    })
}

fn fallback_line(call: &serde_json::Value) -> Option<String> {
    let fallback = call.get("fallbackTarget")?;
    let model = fallback
        .get("model")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    Some(format!(
        "fallback {model} if the first call cannot start{}",
        if call
            .get("fallbackSameAsBuilder")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            ". It is the model that builds, so its look is a self-review. Say so in the review note"
        } else {
            ""
        }
    ))
}

fn distill_pick(call: &serde_json::Value) -> bool {
    call.get("selfReview")
        .is_some_and(serde_json::Value::is_null)
}

fn solo_lines(ctx: &mut Ctx<'_>, call: &serde_json::Value) {
    if let Some(loop_info) = call.get("loop") {
        let name = loop_info
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        ctx.say(format!(
            "Solo loop {name}. No judge starts: you judge it yourself, in another chair. Deadline {} minutes.",
            call_number(call, "deadlineMinutes")
        ));
        ctx.say(format!("ask      {}", call_text(call, "brief")));
        ctx.say(format!(
            "findings {} (you write this file, then answers.md)",
            call_text(call, "findings")
        ));
        if let Some(steps) = call.get("steps").and_then(serde_json::Value::as_array) {
            for step in steps.iter().filter_map(serde_json::Value::as_str) {
                ctx.say(step);
            }
        }
        return;
    }
    if call.get("noRoom").and_then(serde_json::Value::as_bool) == Some(true) {
        let left = call_number(call, "minutesLeft");
        ctx.say(format!(
            "No room for a round. {left} min are left on the clock and a round needs at least {}. Stop the rounds. Say why the review was skipped with `100x run set review '{{\"status\":\"unreviewed\",\"note\":\"no time left for a round: {left} min on the clock\"}}'`, then run `100x finish`. It warns about this and does not fail.",
            core::MIN_JUDGE_MINUTES
        ));
        return;
    }
    let round = call
        .get("round")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if round.get("done").and_then(serde_json::Value::as_bool) == Some(true) {
        ctx.say(format!(
            "All rounds are done, {} of {} held. Run `100x finish`.",
            round
                .get("held")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            round
                .get("total")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
        ));
        return;
    }
    let lens = round
        .get("lens")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    ctx.say(format!(
        "Solo round {} of {}, {}{}. No judge starts: you judge it yourself. Deadline {} minutes.",
        round
            .get("slot")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        round
            .get("total")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        rounds::lens_name(lens),
        if round.get("open").and_then(serde_json::Value::as_bool) == Some(true) {
            ", open"
        } else {
            ""
        },
        call_number(call, "deadlineMinutes")
    ));
    ctx.say(format!("brief    {}", call_text(call, "brief")));
    ctx.say(format!(
        "findings {} (you write this file)",
        call_text(call, "findings")
    ));
    ctx.say("Commit first. Read the brief in full and take the seat it names. Write the suspicions before you run anything, test them, then write the findings and the Ready to ship line. Only then write triage.md, fix, commit and run `100x triage`. `100x ref solo` has the whole procedure.");
}

fn start_line(call: &serde_json::Value, loop_name: Option<&str>) -> String {
    if call_text(call, "via") == "command" {
        return match loop_name {
            Some(name) => format!("Run `100x review-run --loop {name}`."),
            None => "Run `100x review-run`.".to_owned(),
        };
    }
    call_text(call, "startInCursor").to_owned()
}

pub fn run_review_call(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(argv, &[("json", false), ("loop", true)], false)?;
    let root = crate::project::require_root(&ctx.cwd, &ctx.global)?;
    let loaded = crate::config::load(&root, &ctx.global)?;
    let call = core::review_call(
        &root,
        &loaded.effective,
        parsed.value("loop"),
        chrono::Utc::now(),
    )?;
    if parsed.flag("json") {
        ctx.say(serde_json::to_string_pretty(&call).unwrap_or_default());
        return Ok(0);
    }
    if call.get("solo").and_then(serde_json::Value::as_bool) == Some(true) {
        solo_lines(ctx, &call);
        return Ok(0);
    }
    if call.get("enabled").and_then(serde_json::Value::as_bool) == Some(false) {
        ctx.say("Review is off in config. Run `100x run set review '{\"status\":\"unreviewed\",\"note\":\"review is off in config\"}'`.");
        return Ok(0);
    }
    if call.get("noRoom").and_then(serde_json::Value::as_bool) == Some(true) {
        let left = call_number(&call, "minutesLeft");
        ctx.say(format!(
            "No room for a judge. {left} min are left on the clock and a judge needs at least {}. Stop the rounds. Say why the review was skipped with `100x run set review '{{\"status\":\"unreviewed\",\"note\":\"no time left for a judge: {left} min on the clock\"}}'`, then run `100x finish`. It warns about this and does not fail.",
            core::MIN_JUDGE_MINUTES
        ));
        return Ok(0);
    }
    if let Some(loop_info) = call.get("loop") {
        let name = loop_info
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let options = options_text(&call);
        ctx.say(format!(
            "Loop judge {name}. {}{}. Deadline {} minutes.",
            model_name(&call),
            if options.is_empty() {
                String::new()
            } else {
                format!(", {options}")
            },
            call_number(&call, "deadlineMinutes")
        ));
        ctx.say(format!("ask      {}", call_text(&call, "brief")));
        ctx.say(format!(
            "findings {} (the judge writes this file)",
            call_text(&call, "findings")
        ));
        if distill_pick(&call) {
            ctx.say(DISTILL_PICKS);
        }
        if let Some(line) = self_review_line(&call, &model_name(&call)) {
            ctx.say(line);
        }
        if let Some(line) = fallback_line(&call) {
            ctx.say(line);
        }
        ctx.say(start_line(&call, Some(name)));
        return Ok(0);
    }
    let round = call
        .get("round")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if round.get("done").and_then(serde_json::Value::as_bool) == Some(true) {
        ctx.say(format!(
            "All rounds are done, {} of {} held. Run `100x finish`.",
            round
                .get("held")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            round
                .get("total")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
        ));
        return Ok(0);
    }
    let lens = round
        .get("lens")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    ctx.say(format!(
        "Round {} of {}, {}{}.",
        round
            .get("slot")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        round
            .get("total")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        rounds::lens_name(lens),
        if round.get("open").and_then(serde_json::Value::as_bool) == Some(true) {
            ", open"
        } else {
            ""
        }
    ));
    let options = options_text(&call);
    ctx.say(format!(
        "Review is on. {}{}{}. Deadline {} minutes.",
        model_name(&call),
        provider_text(&call),
        if options.is_empty() {
            String::new()
        } else {
            format!(", {options}")
        },
        call_number(&call, "deadlineMinutes")
    ));
    if distill_pick(&call) {
        ctx.say(DISTILL_PICKS);
    }
    ctx.say(format!("brief    {}", call_text(&call, "brief")));
    ctx.say(format!(
        "findings {} (the judge writes this file)",
        call_text(&call, "findings")
    ));
    if let Some(line) = self_review_line(&call, &model_name(&call)) {
        ctx.say(line);
    }
    if let Some(line) = fallback_line(&call) {
        ctx.say(line);
    }
    ctx.say(start_line(&call, None));
    Ok(0)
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
        let code = if state == "exited" {
            match out.get("code").and_then(serde_json::Value::as_i64) {
                Some(code) => format!(" with code {code}"),
                None => " with code NaN".to_owned(),
            }
        } else {
            String::new()
        };
        let model = out
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|model| !model.is_empty())
            .unwrap_or("its own model");
        let minutes = out
            .get("minutes")
            .and_then(serde_json::Value::as_i64)
            .map_or_else(|| "NaN".to_owned(), |minutes| minutes.to_string());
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

/// `--list` shows 60 UTF-16 units with whitespace runs collapsed, as upstream does.
fn listed_task(text: &str) -> String {
    let mut units = 0;
    let cut: String = text
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 60
        })
        .collect();
    let mut out = String::new();
    let mut space = false;
    for c in cut.chars() {
        if c.is_whitespace() {
            if !space {
                out.push(' ');
                space = true;
            }
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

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
                helper.at.as_deref().unwrap_or("undefined"),
                helper.model.as_deref().unwrap_or("null"),
                helper.id,
                listed_task(&helper.task)
            ));
        }
        return Ok(0);
    }
    let loaded = crate::config::load(&root, &ctx.global)?;
    let requested = match parsed.value("requested") {
        Some(requested) => requested.to_owned(),
        None => loaded
            .effective
            .get("review")
            .and_then(|review| review.get("model"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
    };
    if requested.is_empty() {
        return Err(crate::Fail::new(
            "Say which model you asked for with --requested <model>. There is no judge model in config to default to.",
        ));
    }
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

pub const TRIAGE_USAGE: &str = "
100x triage [--json]

Checks that every finding in .100x/review/findings.md has a decision in .100x/review/triage.md.
Triage lines look like \"F3 accept. fixed in a1b2c3\", \"F4 reject. the button is hidden on purpose\" or \"F5 defer. needs a backend\".
Every decision needs a reason. A blocker cannot be deferred. Exit code 1 when anything is missing.
When the triage is complete the round is closed and archived, and the output says which round comes next.
With review.grind on (the 100x-grind skill sets it) the output also says whether the judge green lit the work, and the rounds
go on until it does, until three ship tests in a row bring nothing better, or until the round limit.
`100x finish` runs the same check for a reviewed run and takes the counts from it.
";

fn pad(text: &str, width: usize) -> String {
    format!("{text:<width$}")
}

pub fn run_triage(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(argv, &[("json", false)], false)?;
    let root = crate::project::require_root(&ctx.cwd, &ctx.global)?;
    let loaded = crate::config::load(&root, &ctx.global)?;
    let review = loaded
        .effective
        .get("review")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let total = rounds::planned_for(&rounds::read_state(&root).entries, &review);
    let result = core::check_triage(&root);
    let closed = if result.errors.is_empty() {
        rounds::close_round(&root, total, &result.outcome(), chrono::Utc::now())?
    } else {
        None
    };
    if parsed.flag("json") {
        ctx.say(serde_json::to_string_pretty(&result).unwrap_or_default());
    } else {
        for row in &result.rows {
            ctx.say(format!(
                "{} {} {} {}{}",
                pad(&row.id, 4),
                pad(&row.severity, 8),
                pad(row.decision.as_deref().unwrap_or("UNTRIAGED"), 9),
                row.title,
                if row.reason.is_empty() {
                    String::new()
                } else {
                    format!(". {}", row.reason)
                }
            ));
        }
        if let Some(summary) = &result.summary {
            ctx.say(format!(
                "{} findings. {} accepted, {} rejected, {} deferred, {} untriaged.",
                summary.flags,
                summary.accepted,
                summary.rejected,
                summary.deferred,
                summary.untriaged
            ));
        }
        for warning in &result.warnings {
            ctx.say(format!("warn  {warning}"));
        }
        for error in &result.errors {
            ctx.say(format!("error {error}"));
        }
        if result.errors.is_empty() {
            ctx.say("triage complete");
            let entries = rounds::read_state(&root).entries;
            if let Some(closed) = &closed {
                ctx.say(format!(
                    "Round {} of {total} closed, {}. Ready to ship: {}.",
                    closed
                        .get("slot")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0),
                    rounds::lens_name(
                        closed
                            .get("lens")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                    ),
                    match closed.get("ready") {
                        None | Some(serde_json::Value::Null) => "the judge did not say".to_owned(),
                        Some(serde_json::Value::Bool(true)) => "yes".to_owned(),
                        _ => "no".to_owned(),
                    }
                ));
            }
            let planned = rounds::planned_for(&entries, &review);
            let next = rounds::next_slot(&entries, planned);
            let grind = review.get("grind").and_then(serde_json::Value::as_bool) == Some(true);
            let verdict = rounds::grind_verdict(&entries);
            if let Some(next) = next {
                let rounds_setting = review
                    .get("rounds")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                let not_green = grind && rounds::next_slot(&entries, rounds_setting).is_none();
                ctx.say(format!(
                    "{}Next, `100x brief` for round {next} of {planned}, {}.",
                    if not_green { "Not green yet. " } else { "" },
                    rounds::lens_name(rounds::lens_for(next, planned))
                ));
            } else if grind && verdict.state == "green" {
                ctx.say(format!(
                    "{} {} rounds held. Fix what is accepted, then `100x finish`.",
                    rounds::grind_words(&verdict).unwrap_or_default(),
                    entries.len()
                ));
            } else if grind && let Some(words) = rounds::grind_words(&verdict) {
                ctx.say(format!(
                    "{words} {} rounds held. Stop here and say what the judges keep saying, then `100x finish`.",
                    entries.len()
                ));
            } else {
                ctx.say(format!(
                    "All rounds are done, {} of {planned} held. Fix what is accepted, then `100x finish`.",
                    entries.len()
                ));
            }
        }
    }
    Ok(if result.errors.is_empty() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use crate::cli::tests::run_in;

    #[test]
    fn a_status_without_a_readable_start_says_started_nan_minutes_ago() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x/review")).expect("state");
        fs::write(
            project.path().join(".100x/review/run.json"),
            r#"{"pid":999999,"model":"m"}"#,
        )
        .expect("record");
        fs::write(project.path().join(".100x/review/run.exit"), "0").expect("exit");
        let (code, out, _) = run_in(project.path(), global.path(), &["review-run", "--status"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("started NaN minutes ago"), "{out}");
    }

    #[test]
    fn an_empty_requested_model_is_an_error_even_when_config_names_one() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x")).expect("state");
        fs::write(
            project.path().join(".100x/config.json"),
            r#"{"review":{"model":"judge-model"}}"#,
        )
        .expect("config");
        let (code, _, err) = run_in(
            project.path(),
            global.path(),
            &["review-verify", "--requested", ""],
        );
        assert_ne!(code, 0, "{err}");
        assert!(err.contains("Say which model you asked for"), "{err}");
    }

    #[test]
    fn a_status_says_code_zero_for_an_empty_exit_file_and_nan_for_garbage() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x/review")).expect("state");
        fs::write(
            project.path().join(".100x/review/run.json"),
            r#"{"pid":999999,"startedAt":"2026-12-07T10:00:00Z","model":"m"}"#,
        )
        .expect("record");
        fs::write(project.path().join(".100x/review/run.exit"), "not a number").expect("exit");
        let (code, out, _) = run_in(project.path(), global.path(), &["review-run", "--status"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("with code NaN"), "{out}");
        fs::write(project.path().join(".100x/review/run.exit"), "").expect("exit");
        let (code, out, _) = run_in(project.path(), global.path(), &["review-run", "--status"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("with code 0"), "{out}");
    }

    #[test]
    fn review_options_are_written_as_javascript_strings() {
        let call = json!({
            "delegateTask": { "target": { "options": { "temperature": 1.0, "tags": [1, 2] } } }
        });
        assert_eq!(super::options_text(&call), "temperature 1, tags 1,2");
    }

    #[test]
    fn brief_out_normalizes_a_parent_folder_like_path_resolve() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x")).expect("state");
        fs::write(project.path().join(".100x/project.md"), "# Demo\n").expect("project");
        let cwd = project.path().join("sub");
        fs::create_dir_all(&cwd).expect("sub");
        let (code, out, _) = run_in(&cwd, global.path(), &["brief", "--out", "../b.md"]);
        assert_eq!(code, 0, "{out}");
        let wanted = project.path().join("b.md");
        assert!(wanted.exists(), "{out}");
        assert!(
            out.contains(&wanted.display().to_string()),
            "expected {} in {out}",
            wanted.display()
        );
    }

    #[test]
    fn an_empty_brief_out_is_no_out_flag() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x")).expect("state");
        fs::write(project.path().join(".100x/project.md"), "# Demo\n").expect("project");
        let (code, out, err) = run_in(project.path(), global.path(), &["brief", "--out", ""]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(!out.starts_with("brief "), "{out}");
        assert!(
            project.path().join(".100x/review/brief.md").exists(),
            "{out}"
        );
    }

    #[test]
    fn review_verify_list_keeps_task_space_and_names_a_missing_model() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x")).expect("state");
        fs::write(
            project.path().join(".100x/helpers.jsonl"),
            "{\"agentId\":\"a1\",\"type\":\"x100-judge\",\"task\":\"  judge   task  \",\"source\":\"distill\"}\n",
        )
        .expect("ledger");
        let (code, out, err) = run_in(project.path(), global.path(), &["review-verify", "--list"]);
        assert_eq!(code, 0, "{out}{err}");
        let expected = format!("undefined  {:<26} {}  {}", "null", "a1", " judge task ");
        assert!(out.contains(&expected), "{out}");
    }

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
    fn hours_far_past_the_calendar_do_not_abort_the_command() {
        let project = tempfile::tempdir().expect("project");
        let global = tempfile::tempdir().expect("global");
        fs::create_dir_all(project.path().join(".100x")).expect("state");
        fs::write(project.path().join(".100x/helpers.jsonl"), "").expect("ledger");
        let (code, out, _) = run_in(
            project.path(),
            global.path(),
            &["review-verify", "--requested", "m", "--hours", "1e12"],
        );
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("unknown"), "{out}");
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
