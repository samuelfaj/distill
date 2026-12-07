// Modified for Distill by Samuel Fajreldines, 2026.
//! Everything `100x finish` refuses and warns about (upstream `lib/finish.mjs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::project::must_not_break::{
    check_must_not_break, must_not_break_list, must_not_break_outcome,
};
use crate::project::prompt::{check_prompt, verify_on};
use crate::project::{
    final_matrix, pass_names, read_asks, read_run, run_rows, started_at, state_file,
    target_is_ours, target_matches_run,
};
use crate::review::core::{check_triage, judge_room, points_at_something, review_call};
use crate::review::rounds::{
    edited_after_close, lens_for, next_slot, pending_entry, planned_for, planned_rounds,
    round_status, rounds_summary,
};
use crate::runlog::clock::{clock_span, clock_status, fill_gate};
use crate::runlog::runfile::{list_problems, modern};
use crate::shots::inspect_image;
use crate::solo::{late_clock, solo_problems};
use crate::verify::{self, Required};
use crate::{Fail, config, git};

/// The result of checking a run: what stops it, what to say, and the run when it could be read.
#[derive(Debug, Clone, Default)]
pub struct Validate {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub run: Option<Value>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn present(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

/// A whole number the way `Number.isInteger` reads JSON: `3` and `3.0` both count.
pub(super) fn whole_number(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    if let Some(whole) = number.as_i64() {
        return Some(whole);
    }
    let float = number.as_f64()?;
    (float.is_finite()
        && float.fract() == 0.0
        && float >= i64::MIN as f64
        && float <= i64::MAX as f64)
        .then_some(float as i64)
}

pub(super) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

fn millis(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|date| date.timestamp_millis())
}

fn date_ms(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_str).and_then(millis)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Cuts text at `max` UTF-16 units, as JavaScript `slice` does.
fn slice(text: &str, max: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

fn within(parent: &Path, child: &Path) -> bool {
    child == parent || child.starts_with(parent)
}

fn check_hero(root: &Path, hero_value: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let warnings = Vec::new();
    let Some(hero) = hero_value
        .and_then(Value::as_str)
        .filter(|hero| !hero.trim().is_empty())
    else {
        return (
            vec!["hero is missing, give the path of a screenshot".to_owned()],
            warnings,
        );
    };
    let Ok(home) = dunce::canonicalize(root) else {
        return (vec![format!("hero {hero} does not exist")], warnings);
    };
    let Ok(real) = dunce::canonicalize(root.join(hero)) else {
        return (vec![format!("hero {hero} does not exist")], warnings);
    };
    if !within(&home, &real) {
        return (
            vec![format!(
                "hero {hero} is outside the project folder. Copy the screenshot into the project first"
            )],
            warnings,
        );
    }
    let image = inspect_image(&real);
    let problems: Vec<&Value> = image
        .get("problems")
        .and_then(Value::as_array)
        .map(|problems| problems.iter().collect())
        .unwrap_or_default();
    let mut errors = Vec::new();
    for problem in &problems {
        errors.push(format!("hero {hero} {}", problem.as_str().unwrap_or("")));
    }
    let kind = image.get("type").and_then(Value::as_str).unwrap_or("");
    if problems.is_empty() && kind != "png" {
        errors.push(format!(
            "hero {hero} is a {}. A hero is a PNG screenshot, because only a PNG can be checked for a blank page. Pick one from .100x/shots/final, or take it with `100x shots`",
            kind.to_uppercase()
        ));
    } else if problems.is_empty() && image.get("dominantShare").is_none() {
        errors.push(format!(
            "hero {hero} is a PNG this check cannot read (16 bit, interlaced or with a palette), so it cannot tell a blank page from a real one. Use a screenshot `100x shots` wrote, from .100x/shots/final"
        ));
    }
    let mut warnings = warnings;
    if !within(&home.join(".100x").join("shots"), &real) {
        warnings.push(format!(
            "hero {hero} is not one of the 100x shots screenshots. Pick it from the final matrix when you can"
        ));
    }
    (errors, warnings)
}

fn check_matrix(
    root: &Path,
    global: &Path,
    run: &Value,
    errors: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Option<Value> {
    let matrix = final_matrix(root, global);
    let Some(matrix) = matrix else {
        if present(run.get("matrixSkipped")) {
            warnings.push(format!(
                "no resolution matrix, skipped because {}",
                text(run, "matrixSkipped").trim()
            ));
        } else {
            errors.push(
                "no resolution matrix. Run `100x shots <url> --label final --matrix all`. A project with no screen records the reason with `100x run set matrixSkipped \"<reason>\"`"
                    .to_owned(),
            );
        }
        return None;
    };
    let started = started_at(root).and_then(|at| millis(&at));
    let label = text(&matrix, "label");
    let sealed = matrix.get("sealed").and_then(Value::as_bool) == Some(true);
    let target = matrix.get("target").and_then(Value::as_str).unwrap_or("");
    if !sealed {
        errors.push(format!(
            "the {label} matrix was not written by `100x shots`, or it was changed after it was, so it does not count. Run `100x shots <url> --label {label} --matrix all` again. The tool signs what it measures"
        ));
    }
    if sealed && target_is_ours(root, target, Some(run)) && !target_matches_run(target, Some(run)) {
        errors.push(format!(
            "the {label} matrix looked at {target}, but run.json says the app opens at {}. The screens have to be of what the owner opens. Run `100x shots {} --label {label} --matrix all` against the running app, or correct the address with `100x run set url`",
            text(run, "url"),
            text(run, "url")
        ));
    }
    if sealed && !target_is_ours(root, target, Some(run)) {
        errors.push(format!(
            "the {label} matrix looked at {}, which is not this project. A screen run has to look at a file inside the project or a page served from this machine. Run `100x shots <your address> --label {label} --matrix all` on the prototype",
            if target.is_empty() { "no page" } else { target }
        ));
    }
    if let Some(at) = date_ms(&matrix, "startedAt")
        && let Some(started) = started
        && at < started
    {
        errors.push(format!(
            "the {label} matrix ran at {}, before this run started, so it measured other code. Run `100x shots` again",
            text(&matrix, "startedAt")
        ));
    }
    let broken = matrix
        .pointer("/totals/broken")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if broken > 0.0 {
        if text(run, "verdict") == "ship" {
            errors.push(format!(
                "verdict is ship but the {label} matrix has {broken} broken findings. Fix them, or call the verdict fine"
            ));
        } else {
            warnings.push(format!(
                "the {label} matrix still has {broken} broken findings"
            ));
        }
    }
    Some(matrix)
}

/// What a fill clock got done: how long it ran, how many rounds were logged, and why it stopped if it did.
pub fn work_summary(root: &Path, now: DateTime<Utc>) -> Option<Value> {
    let status = clock_status(root, now);
    if !truthy(status.get("fill")) {
        return None;
    }
    let set_at = status
        .get("setAt")
        .and_then(Value::as_str)
        .and_then(millis)
        .unwrap_or(0);
    let rounds = run_rows(root)
        .iter()
        .filter(|row| row.get("phase").map(String::as_str) == Some("round"))
        .filter(|row| {
            row.get("ts")
                .and_then(|ts| millis(ts))
                .is_some_and(|at| at >= set_at)
        })
        .count();
    let total = status
        .get("totalMinutes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let minutes = (((now.timestamp_millis() - set_at) as f64) / 60_000.0).round() as i64;
    Some(json!({
        "minutes": minutes.min(total).max(0),
        "rounds": rounds,
        "totalMinutes": total,
        "stoppedEarly": status.pointer("/stopped/reason").cloned().unwrap_or(Value::Null),
    }))
}

fn check_rounds(root: &Path, global: &Path, config: &Value, now: DateTime<Utc>) -> Validate {
    let mut result = Validate::default();
    let triage = check_triage(root);
    let edited = edited_after_close(root);
    if !edited.is_empty() {
        result.warnings.push(format!(
            "the findings of {} {} were changed after {} closed. The counts are the ones from the close",
            if edited.len() == 1 { "round" } else { "rounds" },
            edited.iter().map(i64::to_string).collect::<Vec<_>>().join(", "),
            if edited.len() == 1 { "it" } else { "they" }
        ));
    }
    if !triage.errors.is_empty() {
        return result;
    }
    let review = config.get("review").cloned().unwrap_or(Value::Null);
    let total = planned_rounds(root, &review);
    let status = round_status(root, total);
    let pending = pending_entry(root, total, &triage.outcome(), now);
    let mut entries = status.entries.clone();
    if let Some(pending) = pending {
        entries.push(pending);
    }
    let total = planned_for(&entries, &review);
    let next = next_slot(&entries, total);
    if let Some(next) = next {
        if judge_room(root, config, now).no_room {
            result.warnings.push(format!(
                "the judge held {} of {total} rounds. The clock had no room for round {next}",
                entries.len()
            ));
        } else {
            let lens = crate::review::rounds::lens_name(lens_for(next, total));
            result.errors.push(format!(
                "the judge held {} of {total} rounds. Round {next} ({lens}) is next. Run `100x brief`, start the judge, triage, fix, and ask again",
                entries.len()
            ));
        }
    }
    let _ = global;
    result
}

const READABLE: [(&str, usize); 3] = [("pitch", 240), ("verdictWhy", 320), ("moment", 240)];
const TITLE_MAX: usize = 70;
const STEP_MAX: usize = 200;
const STEPS_MAX: usize = 4;
const SUMMARY_MAX: usize = 400;

pub fn readable_facts(run: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let title = text(run, "title").trim().encode_utf16().count();
    if title > TITLE_MAX {
        errors.push(format!(
            "title is {title} characters, {TITLE_MAX} at most. It is a name: it heads the card and the page, and on a phone it wraps over several lines. Put the rest in the pitch. Cut it with `100x run set title \"<shorter>\"`"
        ));
    }
    for (key, max) in READABLE {
        let length = text(run, key).trim().encode_utf16().count();
        if length > max {
            errors.push(format!(
                "{key} is {length} characters, {max} at most. The owner reads it first, on the report page and in the final message. Say it in one or two plain sentences and keep the numbers for the report. Cut it with `100x run set {key} \"<shorter>\"`"
            ));
        }
    }
    let long: Vec<(usize, usize)> = run
        .get("tryFirst")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .enumerate()
        .map(|(index, step)| {
            (
                index + 1,
                step.as_str().unwrap_or("").trim().encode_utf16().count(),
            )
        })
        .filter(|(_, length)| *length > STEP_MAX)
        .collect();
    if !long.is_empty() {
        errors.push(format!(
            "tryFirst step {} is over {STEP_MAX}. One action a step, in words a stranger follows. Write the list again with `100x run set tryFirst '[\"step one\",\"step two\"]'`",
            long.iter()
                .map(|(number, length)| format!("{number} ({length} characters)"))
                .collect::<Vec<_>>()
                .join(" and ")
        ));
    }
    for check in must_not_break_list(Some(run)) {
        let length = check
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .encode_utf16()
            .count();
        if length > SUMMARY_MAX {
            let kind = check.get("kind").and_then(Value::as_str);
            let check_name = kind.unwrap_or("the check");
            let kind_path = kind.unwrap_or("<kind>");
            errors.push(format!(
                "the must-not-break summary for {check_name} is {length} characters, {SUMMARY_MAX} at most. Keep the numbers and the red run, and leave the story to .100x/must-not-break/{kind_path}.txt. Write it again with `100x run set mustNotBreak '<json>'`"
            ));
        }
    }
    errors
}

const MOCKUP_CLOCK_MAX: i64 = 45;
const MOCKUP_SET_WITHIN: i64 = 20;

fn check_mockup(root: &Path, run: &Value, passes: &[String]) -> Vec<String> {
    let mut errors = Vec::new();
    let polish = run.get("polishPasses");
    let polished = polish
        .and_then(Value::as_f64)
        .is_some_and(|count| count > 0.0);
    if !passes.is_empty() || polished {
        errors.push(format!(
            "run.json says mode mockup, but this run has polish passes ({}). A mockup has none. A run that was polished is a normal run: take the flag off with `100x run unset mode`, and a judge looks at it",
            if passes.is_empty() {
                format!("polishPasses {}", super::report::js_number(polish))
            } else {
                passes.join(", ")
            }
        ));
    }
    if !root.join("MOCKUP.md").exists() {
        errors.push(
            "a mockup writes MOCKUP.md in the project folder: the question, the verdict, the run command, what is fake. The 100x-mockup skill has the list"
                .to_owned(),
        );
    }
    let clock = clock_span(root);
    let late = clock.map_or(0, |clock| {
        let began = started_at(root)
            .and_then(|at| millis(&at))
            .unwrap_or(clock.set_at.timestamp_millis());
        ((clock.set_at.timestamp_millis() - began) as f64 / 60_000.0).round() as i64
    });
    match clock {
        None => errors.push(
            "a mockup keeps its own short clock, and this run has none. A mockup starts with `100x clock set +15m`"
                .to_owned(),
        ),
        Some(clock)
            if clock.minutes > MOCKUP_CLOCK_MAX || late > MOCKUP_SET_WITHIN =>
        {
            errors.push(format!(
                "a mockup keeps a short clock set when it starts (`100x clock set +15m`). This run's clock is {} minutes and was set {} minutes after the run began, so the run did not start as a mockup",
                clock.minutes,
                late.max(0)
            ));
        }
        Some(_) => {}
    }
    errors
}

const SHELL_JOINS: &str = "&&|\\|\\||[;|]|\\bcd\\b";
const PACKAGE_RUNNERS: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];
const INTERPRETERS: [&str; 8] = [
    "node", "deno", "python", "python3", "ruby", "bash", "sh", "php",
];
const OPENERS: [&str; 2] = ["open", "xdg-open"];
const ELSEWHERE_FLAGS: [&str; 7] = [
    "--prefix",
    "-C",
    "--cwd",
    "--dir",
    "--workspace",
    "-w",
    "--filter",
];

fn unquote(word: &str) -> &str {
    word.trim_matches(['"', '\''])
}

fn file_part(word: &str) -> &str {
    word.split(['#', '?']).next().unwrap_or(word)
}

fn is_here(root: &Path, file: &str) -> bool {
    file.contains(['$', '*', '`', ':', '~']) || root.join(file_part(file)).exists()
}

fn script_file() -> &'static Regex {
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\.(?:[cm]?js|jsx|tsx?|py|rb|php|sh|html?)$").expect("script file")
    });
    &SCRIPT
}

fn missing_file(root: &Path, file: &str, verb: &str) -> Option<String> {
    if script_file().is_match(file_part(file)) && !is_here(root, file) {
        Some(format!(
            "{verb} {file}, and the project folder has no such file"
        ))
    } else {
        None
    }
}

fn scripts_of(root: &Path) -> Result<Option<Vec<String>>, ()> {
    let text = match fs::read_to_string(root.join("package.json")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let value: Value = serde_json::from_str(&text).map_err(|_| ())?;
    let scripts = match value.get("scripts") {
        None => Vec::new(),
        Some(Value::Object(map)) => map.keys().cloned().collect(),
        Some(_) => Vec::new(),
    };
    Ok(Some(scripts))
}

/// A command the report page runs from the project folder that cannot start there.
pub fn run_cmd_problem(root: &Path, command: &str) -> Option<String> {
    static JOINS: LazyLock<Regex> = LazyLock::new(|| Regex::new(SHELL_JOINS).expect("shell joins"));
    if JOINS.is_match(command) {
        return None;
    }
    let words: Vec<&str> = command
        .split_whitespace()
        .map(unquote)
        .filter(|word| {
            !word.is_empty()
                && !Regex::new(r"^[A-Za-z_]\w*=")
                    .expect("assignment")
                    .is_match(word)
        })
        .collect();
    let (tool, args) = words.split_first()?;
    if args
        .iter()
        .any(|arg| ELSEWHERE_FLAGS.contains(&arg.split('=').next().unwrap_or(arg)))
    {
        return None;
    }
    if PACKAGE_RUNNERS.contains(tool) {
        let verb = args.first().copied().unwrap_or("");
        let script = if verb == "run" || verb == "run-script" {
            args.get(1).copied()
        } else {
            match (*tool, verb) {
                ("npm", "start" | "test") => Some(verb),
                ("pnpm" | "yarn" | "bun", "start" | "test" | "dev") => Some(verb),
                _ => None,
            }
        };
        let script = script.filter(|script| !script.starts_with('-'))?;
        if script_file().is_match(script) {
            return missing_file(root, script, "runs");
        }
        let scripts = match scripts_of(root) {
            Ok(Some(scripts)) => scripts,
            Ok(None) => {
                return Some(format!(
                    "runs the package script \"{script}\", and the project folder has no package.json"
                ));
            }
            Err(()) => return None,
        };
        if scripts.iter().any(|name| name == script) {
            return None;
        }
        if *tool == "npm" && script == "start" && root.join("server.js").exists() {
            return None;
        }
        return Some(format!(
            "runs the package script \"{script}\", and package.json has {}",
            if scripts.is_empty() {
                "no scripts".to_owned()
            } else {
                format!("only {}", scripts.join(", "))
            }
        ));
    }
    if INTERPRETERS.contains(tool) {
        if args
            .iter()
            .any(|arg| ["-m", "-c", "-e", "-r"].contains(arg))
        {
            return None;
        }
        let rest = if *tool == "deno"
            && args
                .first()
                .is_some_and(|arg| ["run", "serve"].contains(arg))
        {
            &args[1..]
        } else {
            args
        };
        let file = rest.iter().find(|arg| !arg.starts_with('-'))?;
        return missing_file(root, file, "runs");
    }
    if OPENERS.contains(tool) {
        let mut targets = Vec::new();
        let mut index = 0;
        while index < args.len() {
            if args[index] == "-a" || args[index] == "-b" {
                index += 1;
            } else if !args[index].starts_with('-') {
                targets.push(args[index]);
            }
            index += 1;
        }
        if targets.is_empty() || targets.iter().any(|target| is_here(root, target)) {
            return None;
        }
        let page = Regex::new(r"(?i)\.html?$").expect("page file");
        if page.is_match(file_part(targets[0])) {
            return Some(format!(
                "opens {}, and the project folder has no such file",
                targets[0]
            ));
        }
        return None;
    }
    if tool.contains('/') && !is_here(root, tool) {
        return Some(format!(
            "runs {tool}, and the project folder has no such file"
        ));
    }
    None
}

fn same_as_builder(config: &Value, review: &Value) -> bool {
    let model = review.get("model").and_then(Value::as_str).unwrap_or("");
    !model.is_empty() && config.pointer("/builder/model").and_then(Value::as_str) == Some(model)
}

fn judge_file_problem(text: &str) -> bool {
    static JUDGED: LazyLock<Regex> = LazyLock::new(|| {
        // JavaScript's `^` in multiline mode also follows a lone `\r`, U+2028 and U+2029.
        Regex::new(r"(?i)(?:^|[\r\n\u{2028}\u{2029}])Judged by:").expect("judged by")
    });
    static DRIFTING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?imR)^Drifting: (yes|no)$").expect("drifting"));
    static BETTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?imR)^Better: (yes|no)$").expect("better"));
    !JUDGED.is_match(text) || !DRIFTING.is_match(text) || !BETTER.is_match(text)
}

fn asks_of(root: &Path) -> (bool, Vec<Value>) {
    let found = read_asks(root);
    (
        found.get("found").and_then(Value::as_bool).unwrap_or(false),
        found
            .get("asks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    )
}

fn stage_tags(root: &Path) -> Vec<String> {
    git::git(root, &["tag", "-l", "100x/*"])
        .unwrap_or_default()
        .lines()
        .filter(|tag| !tag.is_empty() && !tag.starts_with("100x/archive/"))
        .map(str::to_owned)
        .collect()
}

/// Checks a run and says what stops it, without writing anything.
pub fn validate_run(root: &Path, global: &Path, now: DateTime<Utc>) -> Result<Validate, Fail> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let gate = fill_gate(root, now);
    if !gate.ok
        && let Some(message) = gate.message
    {
        errors.push(message);
    }
    let work = work_summary(root, now);
    if let Some(stopped) = work
        .as_ref()
        .and_then(|work| work.get("stoppedEarly"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        warnings.push(format!("the fill clock was stopped early. {stopped}"));
    } else if let Some(work) = &work {
        let minutes = work.get("minutes").and_then(Value::as_i64).unwrap_or(0);
        let rounds = work.get("rounds").and_then(Value::as_i64).unwrap_or(0);
        if rounds < minutes / 120 {
            warnings.push(format!(
                "{minutes} minutes of work but only {rounds} rounds logged. Log each round with `100x log round \"<lens>\" \"<what changed or why nothing>\" \"<evidence>\"`"
            ));
        }
    }
    let run = match read_run(root) {
        Ok(Value::Null) => {
            errors.push(
                ".100x/run.json does not exist. Create it with `100x run set title \"<title>\"` and the other keys. The list is in skills/100x/references/finish.md."
                    .to_owned(),
            );
            return Ok(Validate {
                errors,
                warnings,
                run: None,
            });
        }
        Ok(run) => run,
        Err(error) => return Err(error),
    };
    let shape = list_problems(&run);
    if !shape.is_empty() {
        errors.extend(shape);
        return Ok(Validate {
            errors,
            warnings,
            run: None,
        });
    }

    let need = |ok: bool, message: &str, errors: &mut Vec<String>| {
        if !ok {
            errors.push(message.to_owned());
        }
    };
    need(present(run.get("title")), "title is missing", &mut errors);
    need(
        present(run.get("pitch")),
        "pitch is missing, write one sentence",
        &mut errors,
    );
    let verdict = text(&run, "verdict");
    need(
        ["ship", "fine", "dud"].contains(&verdict),
        "verdict must be one of ship, fine, dud",
        &mut errors,
    );
    need(
        present(run.get("verdictWhy")),
        "verdictWhy is missing, write one sentence with the evidence",
        &mut errors,
    );
    need(
        present(run.get("moment")),
        "moment is missing, name the signature moment",
        &mut errors,
    );
    need(present(run.get("runCmd")), "runCmd is missing", &mut errors);
    let run_cmd = text(&run, "runCmd");
    if present(run.get("runCmd"))
        && let Some(problem) = run_cmd_problem(root, run_cmd)
    {
        errors.push(format!(
            "runCmd ({run_cmd}) {problem}. The report page runs it in the project folder, so it has to start the prototype from there. Fix the command with `100x run set runCmd \"<command>\"`, or add what it needs"
        ));
    }
    static TOOL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(^|[\s;&|(`])100x\s").expect("runs the tool"));
    if TOOL.is_match(run_cmd) {
        errors.push(
            "runCmd runs 100x. Write the project's own start command, the one the owner types in the project folder, for example `100x run set runCmd \"npm start\"`, and the address it opens at by default with `100x run set url http://localhost:4173`. The report page sets the port itself"
                .to_owned(),
        );
    }
    let steps = run
        .get("tryFirst")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let step_count = steps.iter().filter(|step| present(Some(step))).count();
    need(
        step_count >= 2,
        "tryFirst needs at least 2 short steps",
        &mut errors,
    );
    need(
        step_count <= STEPS_MAX,
        &format!(
            "tryFirst has {step_count} steps, {STEPS_MAX} at most. The owner reads them on one screen. Keep the steps that reach the moment fastest"
        ),
        &mut errors,
    );
    errors.extend(readable_facts(&run));
    let polish_passes = run.get("polishPasses").and_then(whole_number);
    need(
        polish_passes.is_some_and(|passes| passes >= 0),
        "polishPasses must be a whole number",
        &mut errors,
    );
    let passes = pass_names(root);
    if let Some(passes_count) = polish_passes
        && passes_count > passes.len() as i64
    {
        errors.push(format!(
            "run.json says {} but .100x holds {}. A pass leaves its shots in .100x/shots/pass-N and its judge in .100x/loops/pass-N. Say what really ran with `100x run set polishPasses {}`, or run the missing passes",
            plural(passes_count as usize, "polish pass", "polish passes"), // here passes_count > 0
            if passes.is_empty() {
                "none".to_owned()
            } else {
                format!(
                    "{} ({})",
                    plural(passes.len(), "pass", "passes"),
                    passes.join(", ")
                )
            },
            passes.len()
        ));
    }
    let review = run.get("review").cloned().unwrap_or(Value::Null);
    let status = text(&review, "status");
    need(
        status == "reviewed" || status == "unreviewed",
        "review.status must be reviewed or unreviewed",
        &mut errors,
    );
    let mockup = text(&run, "mode") == "mockup";
    let solo = text(&run, "mode") == "solo";
    if solo {
        errors.extend(solo_problems(root, &run));
    }
    if mockup {
        errors.extend(check_mockup(root, &run, &passes));
    } else {
        let config = config::load(root, global)?.effective;
        let floor = if verdict == "dud" {
            config
                .pointer("/polish/dudPasses")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        } else {
            config
                .pointer("/polish/passes")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        };
        if (passes.len() as i64) < floor {
            let left = if passes.is_empty() {
                "no polish passes".to_owned()
            } else {
                plural(passes.len(), "polish pass", "polish passes")
            };
            let clock = clock_status(root, now);
            let used = clock
                .get("usedPercent")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if matches!(
                clock.get("state").and_then(Value::as_str),
                Some("running" | "passed")
            ) && used >= 80.0
            {
                warnings.push(format!(
                    "this run left {left} behind and a run takes {floor}, but {} percent of the clock was used, so wrap up took over. The report says {} of {floor}",
                    used as i64,
                    passes.len()
                ));
            } else {
                errors.push(format!(
                    "this run left {left} behind and {}. Run the missing {}, each with its judge (stage 4). A run on a clock may finish with fewer once 80 percent of the clock is used. When the owner asked for fewer, `100x config set polish.passes <n> --local` says so, and the report shows it",
                    if verdict == "dud" {
                        format!("a run that needs work takes {floor} (`polish.dudPasses`)")
                    } else {
                        format!("a run takes {floor} (`polish.passes`)")
                    },
                    plural((floor - passes.len() as i64).max(0) as usize, "pass", "passes")
                ));
            }
        }
    }
    if status == "unreviewed" {
        need(
            present(review.get("note")),
            "an unreviewed run needs review.note with the reason",
            &mut errors,
        );
        let config = config::load(root, global)?.effective;
        let call = review_call(root, &config, None, now).unwrap_or(Value::Null);
        let tried = run_rows(root)
            .iter()
            .any(|row| row.get("phase").map(String::as_str) == Some("review"));
        let owes_round = solo && verdict != "dud";
        let no_room = call.get("noRoom").and_then(Value::as_bool) == Some(true);
        let late = if owes_round { late_clock(root) } else { None };
        if owes_round && !no_room {
            errors.push(
                "review.status is unreviewed, but a solo run judges itself, so no judge can fail to start. Run stage 6 yourself: `100x brief`, `100x review-call`, and the round procedure in `100x ref solo`. UNREVIEWED is for a clock with no room for a round, and the note says so"
                    .to_owned(),
            );
        } else if owes_round && let Some(late) = late {
            errors.push(format!("review.status is unreviewed, but {late}"));
        } else if !solo
            && call.get("enabled").and_then(Value::as_bool) == Some(true)
            && call.get("configured").and_then(Value::as_bool) == Some(true)
            && !tried
            && !mockup
            && !no_room
        {
            errors.push(format!(
                "review.status is unreviewed, but a judge is set up (via {}) and no review attempt is logged. Run stage 6: `100x review-call`, start the judge, log it. UNREVIEWED is for a judge that failed to start, with the failure in the note. Nothing limits how many agents you may start for the judge.",
                call.get("via").and_then(Value::as_str).unwrap_or("")
            ));
        }
    }
    if status == "reviewed" {
        need(
            present(review.get("model")),
            "a reviewed run needs review.model",
            &mut errors,
        );
        need(
            run_rows(root)
                .iter()
                .any(|row| row.get("phase").map(String::as_str) == Some("review")),
            "a reviewed run has no review row in the decision log. Log the judge start with `100x log review \"<what the judge looks at>\" \"<why>\" \"<where it runs>\"`, as stage 6 says",
            &mut errors,
        );
        let config = config::load(root, global)?.effective;
        if !solo && same_as_builder(&config, &review) {
            warnings.push(format!(
                "the judge ({}) is the same model as the builder in your settings, so it shares the builder's blind spots. The report and the final message say so",
                text(&review, "model")
            ));
        }
        for error in check_triage(root).errors {
            errors.push(format!("review. {error}"));
        }
        let rounds = check_rounds(root, global, &config, now);
        errors.extend(
            rounds
                .errors
                .into_iter()
                .map(|error| format!("review. {error}")),
        );
        warnings.extend(rounds.warnings);
    }

    {
        let config = config::load(root, global)?.effective;
        let review_enabled = config
            .pointer("/review/enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if review_enabled || solo {
            let passes = pass_names(root);
            let rounds = run_rows(root)
                .iter()
                .filter(|row| row.get("phase").map(String::as_str) == Some("round"))
                .count();
            let mut loops = passes.clone();
            loops.extend((1..=rounds).map(|index| format!("round-{index}")));
            if final_matrix(root, global).is_some() {
                for name in passes
                    .iter()
                    .filter(|pass| !state_file(root, &["shots", pass]).exists())
                {
                    errors.push(format!(
                        "polish {name} has a judge folder and no pictures. A project with a screen shoots each pass, `100x shots <url> --label {name}`. A project with no screen records why with `100x run set matrixSkipped \"<reason>\"` and has no final matrix."
                    ));
                }
            }
            for name in loops {
                let files: Vec<PathBuf> = ["ask.md", "judge.md", "answers.md"]
                    .iter()
                    .map(|file| state_file(root, &["loops", &name, file]))
                    .collect();
                if !files.iter().all(|file| {
                    file.exists() && file.metadata().map(|meta| meta.len()).unwrap_or(0) > 0
                }) {
                    errors.push(if solo {
                        format!(
                            "loop {name} has no challenge. Write .100x/loops/{name}/ask.md, run `100x review-call --loop {name}` for the steps, write judge.md in another chair, then answer every finding in answers.md."
                        )
                    } else {
                        format!(
                            "loop {name} has no judge. Write .100x/loops/{name}/ask.md, start the judge with `100x review-call --loop {name}`, answer every finding in answers.md. A loop the builder grades itself does not count."
                        )
                    });
                } else {
                    let judged = fs::read(&files[1])
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default();
                    if judge_file_problem(&judged) {
                        errors.push(format!(
                            "loop {name} judge.md does not show how it judged. It must start with a \"Judged by:\" line (looking, running, numbers or words) and end with the Drifting and Better lines. A judge that only read the builder's notes does not count."
                        ));
                    } else {
                        static NO: LazyLock<Regex> =
                            LazyLock::new(|| Regex::new(r"(?imR)^Better: no$").expect("better no"));
                        static YES: LazyLock<Regex> = LazyLock::new(|| {
                            Regex::new(r"(?imR)^Drifting: yes$").expect("drifting yes")
                        });
                        if NO.is_match(&judged) || YES.is_match(&judged) {
                            warnings.push(format!(
                                "loop {name}: its judge ended {}. Finish does not refuse on that. Read .100x/loops/{name}/judge.md before you ship.",
                                if NO.is_match(&judged) {
                                    "Better: no"
                                } else {
                                    "Drifting: yes"
                                }
                            ));
                        }
                    }
                }
            }
        }
    }

    let (hero_errors, hero_warnings) = check_hero(root, run.get("hero"));
    errors.extend(hero_errors);
    warnings.extend(hero_warnings);

    if !(mockup && must_not_break_list(Some(&run)).is_empty()) {
        let after = started_at(root).and_then(|at| millis(&at)).unwrap_or(0);
        let (must_errors, _) = check_must_not_break(root, global, Some(&run), after);
        errors.extend(must_errors);
    }

    let verifying = verify_on(root, global) && !mockup;
    let properties = must_not_break_list(Some(&run))
        .iter()
        .any(|check| check.get("kind").and_then(Value::as_str) == Some("properties"));
    let required = if properties {
        Required::Properties
    } else if verifying {
        Required::Any
    } else {
        Required::Off
    };
    let ledger = verify::check_ledger(root, required, None);
    if !verifying && !mockup {
        warnings.push(
            "verify. property checks are switched off (verify.enabled false), so nothing was verified and the report must say so"
                .to_owned(),
        );
    }
    errors.extend(
        ledger
            .errors
            .into_iter()
            .map(|error| format!("verify. {error}")),
    );
    warnings.extend(
        ledger
            .warnings
            .into_iter()
            .map(|warning| format!("verify. {warning}")),
    );

    let (found, asks) = asks_of(root);
    if !found || asks.is_empty() {
        errors.push(
            "project.md has no \"## Asks\" ledger. List every ask as \"- [ ] text\" and close each one."
                .to_owned(),
        );
    }
    let prompt = check_prompt(root, global)?;
    let unfinished: Vec<String> = prompt
        .get("problems")
        .and_then(Value::as_array)
        .map(|problems| {
            problems
                .iter()
                .filter(|problem| {
                    problem.get("section").and_then(Value::as_str) != Some("Asks")
                        || (found && !asks.is_empty())
                })
                .map(|problem| {
                    problem
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default();
    if !unfinished.is_empty() {
        errors.push(
            "The prompt in project.md is not finished. references/prompt.md in the skill says how to write it."
                .to_owned(),
        );
        errors.extend(unfinished);
    }
    let open: Vec<&Value> = asks
        .iter()
        .filter(|ask| ask.get("status").and_then(Value::as_str) == Some("open"))
        .collect();
    if !open.is_empty() {
        errors.push(format!(
            "{} of {} asks are still open. {}",
            open.len(),
            asks.len(),
            open.iter()
                .map(|ask| format!(
                    "\"{}\"",
                    slice(ask.get("text").and_then(Value::as_str).unwrap_or(""), 48)
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    static DROPPED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)dropped:").expect("dropped"));
    static EVIDENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)evidence:").expect("evidence"));
    for ask in asks
        .iter()
        .filter(|ask| ask.get("status").and_then(Value::as_str) == Some("dropped"))
    {
        let text = ask.get("text").and_then(Value::as_str).unwrap_or("");
        if !DROPPED.is_match(text) {
            errors.push(format!(
                "ask \"{}\" is dropped without a reason. Write \"(dropped: reason)\".",
                slice(text, 48)
            ));
        }
    }
    for ask in asks
        .iter()
        .filter(|ask| ask.get("status").and_then(Value::as_str) == Some("done"))
    {
        let text = ask.get("text").and_then(Value::as_str).unwrap_or("");
        match EVIDENCE.find(text) {
            None => errors.push(format!(
                "ask \"{}\" is closed without evidence. Write \"(evidence: where to look)\".",
                slice(text, 48)
            )),
            Some(hit) => {
                if !points_at_something(&text[hit.end()..]) {
                    errors.push(format!(
                        "ask \"{}\" has evidence that points at nothing a reader can check. Name a commit, a file, a command in backticks or a number, for example \"(evidence: shots/final, 0 broken)\".",
                        slice(text, 48)
                    ));
                }
            }
        }
    }

    check_matrix(root, global, &run, &mut errors, &mut warnings);
    if verdict == "ship" && must_not_break_outcome(Some(&run)) == "fail" {
        errors.push(
            "verdict is ship but a must-not-break check fails. Fix it, or call the verdict fine"
                .to_owned(),
        );
    }
    if run
        .get("features")
        .and_then(Value::as_array)
        .is_some_and(|features| {
            features
                .iter()
                .any(|feature| !present(feature.get("cutHint")))
        })
    {
        warnings.push("some features have no cutHint".to_owned());
    }
    if verdict == "dud" {
        warnings.push(
            "verdict is needs work, the report says what failed and the one change most likely to fix it"
                .to_owned(),
        );
    }

    if git::git(root, &["rev-parse", "--git-dir"]).is_some() {
        if let Some(dirty) =
            git::git(root, &["status", "--porcelain"]).filter(|dirty| !dirty.is_empty())
        {
            let count = dirty.lines().count();
            warnings.push(format!(
                "{count} file{} uncommitted changes. Commit before finish so the run can be rebuilt",
                if count == 1 { " has" } else { "s have" }
            ));
        }
        let polish_tags = stage_tags(root)
            .iter()
            .filter(|tag| tag.starts_with("100x/polish-"))
            .count();
        if let Some(passes) = polish_passes
            && passes > polish_tags as i64
        {
            warnings.push(format!(
                "run.json says {passes} polish passes but git has {polish_tags} polish tags"
            ));
        }
    }
    Ok(Validate {
        errors,
        warnings,
        run: Some(modern(&run)),
    })
}

/// The rows `finish` records in the registry: the run and what the report needs.
pub fn entry_for(root: &Path, global: &Path, run: &Value, now: DateTime<Utc>) -> Value {
    let started = started_at(root).unwrap_or_default();
    let matrix = final_matrix(root, global);
    let (_, asks) = asks_of(root);
    let solo = text(run, "mode") == "solo";
    let config = config::load(root, global)
        .map(|loaded| loaded.effective)
        .unwrap_or(Value::Null);
    let review = if text(run.get("review").unwrap_or(&Value::Null), "status") == "reviewed" {
        let mut review =
            with_triage_counts(root, global, run.get("review").unwrap_or(&Value::Null));
        if (solo || same_as_builder(&config, run.get("review").unwrap_or(&Value::Null)))
            && let Value::Object(map) = &mut review
        {
            map.insert("sameAsBuilder".to_owned(), Value::Bool(true));
        }
        if solo && let Value::Object(map) = &mut review {
            map.insert("solo".to_owned(), Value::Bool(true));
        }
        review
    } else {
        run.get("review").cloned().unwrap_or(Value::Null)
    };
    let mut entry = Map::new();
    if let Value::Object(map) = modern(run) {
        entry.extend(map);
    }
    entry.insert(
        "mustNotBreak".to_owned(),
        Value::Array(
            must_not_break_list(Some(run))
                .into_iter()
                .cloned()
                .collect(),
        ),
    );
    entry.insert("review".to_owned(), review);
    entry.insert(
        "id".to_owned(),
        Value::String(crate::gallery::registry::run_id(root, &started)),
    );
    entry.insert(
        "path".to_owned(),
        Value::String(root.to_string_lossy().into_owned()),
    );
    let hero_rel = hero_rel(root, run);
    entry.insert("heroRel".to_owned(), Value::String(hero_rel));
    entry.insert("startedAt".to_owned(), Value::String(started));
    entry.insert(
        "finishedAt".to_owned(),
        Value::String(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    );
    entry.insert(
        "matrix".to_owned(),
        matrix.map_or(Value::Null, |matrix| {
            json!({
                "label": matrix.get("label").cloned().unwrap_or(Value::Null),
                "matrix": matrix.get("matrix").cloned().unwrap_or(Value::Null),
                "totals": matrix.get("totals").cloned().unwrap_or(Value::Null),
                "viewports": matrix.get("viewports").cloned().unwrap_or(Value::Null),
                "states": matrix.get("states").cloned().unwrap_or(Value::Null),
                "examined": matrix.get("examined").cloned().unwrap_or(Value::Null),
            })
        }),
    );
    entry.insert(
        "asks".to_owned(),
        json!({
            "total": asks.len(),
            "closed": asks.iter().filter(|ask| ask.get("status").and_then(Value::as_str) != Some("open")).count(),
            "dropped": asks.iter().filter(|ask| ask.get("status").and_then(Value::as_str) == Some("dropped")).count(),
        }),
    );
    entry.insert("decisions".to_owned(), json!(run_rows(root).len()));
    entry.insert("tags".to_owned(), json!(stage_tags(root)));
    entry.insert(
        "work".to_owned(),
        work_summary(root, now).unwrap_or(Value::Null),
    );
    Value::Object(entry)
}

fn with_triage_counts(root: &Path, global: &Path, review: &Value) -> Value {
    let mut review = review.clone();
    let settings = config::load(root, global)
        .map(|loaded| loaded.effective)
        .unwrap_or(Value::Null);
    let total = settings
        .pointer("/review/rounds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let usual = config::reported_usual(root, global, "review.rounds")
        .ok()
        .flatten()
        .and_then(|value| value.as_i64());
    let held = rounds_summary(root, total);
    let Value::Object(map) = &mut review else {
        return review;
    };
    if let Some(held) = held {
        let counts = held.get("counts").cloned().unwrap_or(Value::Null);
        map.insert(
            "flags".to_owned(),
            counts.get("flags").cloned().unwrap_or(json!(0)),
        );
        map.insert(
            "fixed".to_owned(),
            counts.get("accepted").cloned().unwrap_or(json!(0)),
        );
        map.insert(
            "rejected".to_owned(),
            counts.get("rejected").cloned().unwrap_or(json!(0)),
        );
        map.insert(
            "deferred".to_owned(),
            counts.get("deferred").cloned().unwrap_or(json!(0)),
        );
        map.insert(
            "severities".to_owned(),
            held.get("severities").cloned().unwrap_or(Value::Null),
        );
        let mut rounds = Map::new();
        for key in ["held", "planned", "lenses", "lastReady"] {
            rounds.insert(
                key.to_owned(),
                held.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        if let Some(usual) = usual
            && usual > total
        {
            rounds.insert("usual".to_owned(), json!(usual));
        }
        if held.get("lastReady") == Some(&Value::Bool(false)) {
            rounds.insert(
                "why".to_owned(),
                json!(
                    crate::gallery::why_not::why_not_ready(&state_file(root, &[]), None)
                        .into_iter()
                        .map(|reason| json!({ "title": reason.title, "state": reason.state }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        map.insert("rounds".to_owned(), Value::Object(rounds));
    } else if let Some(summary) = check_triage(root).summary {
        map.insert("flags".to_owned(), json!(summary.flags));
        map.insert("fixed".to_owned(), json!(summary.accepted));
        map.insert("rejected".to_owned(), json!(summary.rejected));
        map.insert("deferred".to_owned(), json!(summary.deferred));
        map.insert("severities".to_owned(), Value::Object(summary.by_severity));
    }
    review
}

/// The file name the hero is copied to, from the extension of the file it really is.
pub(super) fn hero_rel(root: &Path, run: &Value) -> String {
    let extension = run
        .get("hero")
        .and_then(Value::as_str)
        .and_then(|hero| dunce::canonicalize(root.join(hero)).ok())
        .and_then(|source| {
            source
                .extension()
                .map(|ext| ext.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "png".to_owned());
    format!(".100x/hero.{extension}")
}

/// Fails only when the run cannot be read; the report itself says what is missing.
pub fn refresh_checked(root: &Path, state_dir: &Path) -> Result<(), Fail> {
    let run = read_run(root)?;
    if run.is_null() || !list_problems(&run).is_empty() {
        return Ok(());
    }
    let html = super::report::html_for(root, &crate::paths::global_dir(), &run);
    let file = state_dir.join("REPORT.html");
    let current = fs::read_to_string(&file).unwrap_or_default();
    if current != html {
        fs::write(&file, html)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_judged_by_line_after_a_lone_break_counts() {
        for text in [
            "x\rJudged by: looking\nDrifting: no\nBetter: yes",
            "x\u{2028}Judged by: looking\nDrifting: no\nBetter: yes",
            "x\u{2029}Judged by: looking\nDrifting: no\nBetter: yes",
        ] {
            assert!(!super::judge_file_problem(text), "{text:?}");
        }
    }

    #[test]
    fn text_is_cut_at_forty_eight_utf16_units() {
        let emoji = "😀";
        let text = format!("{}{}{}", "a".repeat(47), emoji, "b");
        assert_eq!(super::slice(&text, 48), "a".repeat(47));
        assert_eq!(super::slice("abcdefghij", 48), "abcdefghij");
    }

    #[test]
    fn a_mockup_with_fractional_polish_passes_names_the_count_as_written() {
        let root = tempfile::tempdir().expect("root");
        let run = json!({"mode": "mockup", "polishPasses": 2.5});
        let errors = super::check_mockup(root.path(), &run, &[]);
        assert!(
            errors
                .iter()
                .any(|error| error.contains("this run has polish passes (polishPasses 2.5)")),
            "{errors:?}"
        );
    }
}
