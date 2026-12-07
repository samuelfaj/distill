// Modified for Distill by Samuel Fajreldines, 2026.
//! The plan file of a night, its briefs, its children and their bookkeeping
//! (upstream `lib/night.mjs`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::review::{delegate, trust};
use crate::runlog::clock::{clock_time, parse_deadline};
use crate::runlog::runfile::modern;
use crate::words::verdict_say;
use crate::{Fail, jsonfile};

pub const MIN_START_MINUTES: i64 = 60;
pub const MAX_ATTEMPTS: i64 = 2;
pub const HOLD_MINUTES: i64 = 10;

const STATES: [&str; 4] = ["waiting", "running", "finished", "blocked"];
const FILLER: [&str; 12] = [
    "a", "an", "the", "of", "with", "for", "and", "to", "about", "that", "in", "on",
];
static SEPARATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*---\s*$").expect("separator"));

fn night_dir(global: &Path) -> PathBuf {
    global.join("night")
}

fn current_file(global: &Path) -> PathBuf {
    night_dir(global).join("current")
}

fn plan_file(global: &Path, id: &str) -> PathBuf {
    night_dir(global).join(format!("{id}.json"))
}

fn iso(date: DateTime<Utc>) -> String {
    date.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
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

/// A moment the way `Date.parse` reads one: an ISO date and time, or a plain date.
pub(crate) fn parse_moment(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Some(date.with_timezone(&Utc));
    }
    // A date-time with no zone is local time, as `Date.parse` reads it; a plain date is UTC.
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|date| date.with_timezone(&Utc));
        }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map(|naive| naive.and_utc())
}

fn read_json(file: &Path) -> Option<Value> {
    let bytes = fs::read(file).ok()?;
    serde_json::from_str(&String::from_utf8_lossy(&bytes)).ok()
}

fn write_plan(global: &Path, plan: &Value) -> Result<(), Fail> {
    let Some(id) = plan.get("id").and_then(Value::as_str) else {
        return Err(Fail::new("A night plan needs an id."));
    };
    jsonfile::write(&plan_file(global, id), plan)?;
    Ok(())
}

pub fn slug_of(text: &str) -> String {
    let mut spaced = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            spaced.push(c);
        } else {
            spaced.push(' ');
        }
    }
    let slug = spaced
        .split_whitespace()
        .filter(|word| !FILLER.contains(word))
        .take(4)
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        "project".to_owned()
    } else {
        slug
    }
}

/// Several briefs in one file, separated by a line holding only `---`.
pub fn split_briefs(text: &str) -> Vec<String> {
    SEPARATOR
        .split(text)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn sound(plan: &Value) -> bool {
    let Some(projects) = plan.get("projects").and_then(Value::as_array) else {
        return false;
    };
    projects.iter().all(|project| {
        project
            .get("slug")
            .and_then(Value::as_str)
            .is_some_and(|slug| !slug.is_empty())
            && project
                .get("dir")
                .and_then(Value::as_str)
                .is_some_and(|dir| !dir.is_empty())
            && project
                .get("state")
                .and_then(Value::as_str)
                .is_some_and(|state| STATES.contains(&state))
            && project
                .get("attempts")
                .and_then(Value::as_i64)
                .is_some_and(|attempts| attempts >= 0)
    }) && plan
        .get("until")
        .and_then(Value::as_str)
        .is_some_and(|until| parse_moment(until).is_some())
        && plan
            .get("parallel")
            .and_then(Value::as_i64)
            .is_some_and(|parallel| parallel > 0)
}

pub fn load_plan(global: &Path, id: Option<&str>) -> Result<Value, Fail> {
    let name = match id {
        Some(id) => Some(id.to_owned()),
        None => fs::read(current_file(global))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
            .filter(|name| !name.is_empty()),
    };
    let plan = name
        .as_deref()
        .and_then(|name| read_json(&plan_file(global, name)))
        .filter(truthy);
    let Some(plan) = plan else {
        return Err(Fail::new(
            "No night is planned. Start one with `100x night start --until 07:00 --brief \"...\" --brief \"...\"`.",
        ));
    };
    if !sound(&plan) {
        let file = plan_file(global, name.as_deref().unwrap_or(""));
        return Err(Fail::new(format!(
            "{} is not a night plan this version wrote: it needs a list of projects with a slug, a folder, a state and a number of attempts, an end time and a whole number of children at once. Start the night again with `100x night start`.",
            file.display()
        )));
    }
    Ok(plan)
}

pub struct StartNight {
    pub briefs: Vec<String>,
    pub mockups: Vec<String>,
    pub until: String,
    pub parallel: f64,
    pub at_once: Option<i64>,
    pub base: PathBuf,
    pub fill: bool,
    pub now: DateTime<Utc>,
}

pub fn start_night(global: &Path, request: StartNight) -> Result<Value, Fail> {
    let mut parallel = request.parallel;
    if let Some(at_once) = request.at_once.filter(|_| !parallel.is_nan()) {
        parallel = parallel.min(at_once as f64);
    }
    let entries: Vec<(String, bool)> = request
        .briefs
        .iter()
        .map(|text| (text.clone(), false))
        .chain(request.mockups.iter().map(|text| (text.clone(), true)))
        .collect();
    if entries.is_empty() {
        return Err(Fail::new(
            "Give at least one brief with --brief \"<text>\", --mockup \"<text>\" or --file <file>.",
        ));
    }
    let now = request.now;
    let deadline = parse_deadline(&request.until, now)?;
    if (deadline - now).num_milliseconds() < MIN_START_MINUTES * 60_000 {
        return Err(Fail::new(format!(
            "A night needs at least {MIN_START_MINUTES} minutes. {} is too close.",
            clock_time(deadline)
        )));
    }
    if !(parallel.is_finite() && parallel.fract() == 0.0 && parallel >= 1.0) {
        return Err(Fail::new("--parallel must be a whole number, 1 or more."));
    }
    let parallel = parallel as i64;
    if request.fill && entries.len() as i64 > parallel {
        return Err(Fail::new(format!(
            "--fill needs every brief to start at once, because each one uses the whole night. {} briefs, {parallel} at once. Add --parallel {}, or drop --fill.",
            entries.len(),
            entries.len()
        )));
    }
    let local = now.with_timezone(&Local);
    let id = format!(
        "night-{:04}{:02}{:02}-{:02}{:02}",
        chrono::Datelike::year(&local),
        chrono::Datelike::month(&local),
        chrono::Datelike::day(&local),
        chrono::Timelike::hour(&local),
        chrono::Timelike::minute(&local)
    );
    let base = &request.base;
    let has_files = |slug: &str| {
        fs::read_dir(base.join(slug))
            .map(|entries| entries.count() > 0)
            .unwrap_or(false)
    };
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let mut projects = Vec::with_capacity(entries.len());
    for (text, mockup) in entries {
        let wanted = slug_of(&text);
        let mut slug = wanted.clone();
        let mut nth = 2;
        while taken.contains(&slug) || has_files(&slug) {
            slug = format!("{wanted}-{nth}");
            nth += 1;
        }
        let existed = has_files(&wanted) && !taken.contains(&wanted);
        taken.insert(slug.clone());
        let dir = base.join(&slug);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("brief.md"), format!("{text}\n"))?;
        let mut project = Map::new();
        project.insert("slug".to_owned(), Value::String(slug));
        project.insert(
            "dir".to_owned(),
            Value::String(dir.to_string_lossy().into_owned()),
        );
        project.insert("state".to_owned(), Value::String("waiting".to_owned()));
        project.insert("attempts".to_owned(), json!(0));
        if mockup {
            project.insert("mode".to_owned(), Value::String("mockup".to_owned()));
        }
        if existed {
            project.insert("existed".to_owned(), Value::String(wanted));
        }
        projects.push(Value::Object(project));
    }
    let mut plan = Map::new();
    plan.insert("id".to_owned(), Value::String(id.clone()));
    plan.insert("createdAt".to_owned(), Value::String(iso(now)));
    plan.insert("until".to_owned(), Value::String(iso(deadline)));
    plan.insert("parallel".to_owned(), json!(parallel));
    plan.insert(
        "base".to_owned(),
        Value::String(base.to_string_lossy().into_owned()),
    );
    plan.insert("ended".to_owned(), Value::Bool(false));
    if request.fill {
        plan.insert("fill".to_owned(), Value::Bool(true));
    }
    plan.insert("projects".to_owned(), Value::Array(projects));
    let plan = Value::Object(plan);
    write_plan(global, &plan)?;
    let file = current_file(global);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(file, format!("{id}\n"))?;
    Ok(plan)
}

fn project_str<'a>(project: &'a Value, key: &str) -> Option<&'a str> {
    project.get(key).and_then(Value::as_str)
}

fn project_i64(project: &Value, key: &str) -> i64 {
    project.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// `finished` comes from the run itself, so a crashed bookkeeping step cannot hide a finished prototype.
fn summarize(project: &Value) -> Value {
    let Some(dir) = project_str(project, "dir") else {
        return project.clone();
    };
    let done = read_json(&Path::new(dir).join(".100x/finished.json"));
    if !done.as_ref().is_some_and(truthy) {
        return project.clone();
    }
    let run =
        modern(&read_json(&Path::new(dir).join(".100x/run.json")).unwrap_or_else(|| json!({})));
    let mut out = project.as_object().cloned().unwrap_or_default();
    out.insert("state".to_owned(), Value::String("finished".to_owned()));
    let title = run
        .get("title")
        .filter(|title| !title.is_null())
        .cloned()
        .unwrap_or_else(|| Value::String(project_str(project, "slug").unwrap_or("").to_owned()));
    let verdict = run
        .get("verdict")
        .filter(|verdict| !verdict.is_null())
        .cloned()
        .unwrap_or_else(|| Value::String("unknown".to_owned()));
    out.insert("title".to_owned(), title);
    out.insert("verdict".to_owned(), verdict);
    Value::Object(out)
}

pub fn night_status(global: &Path, id: Option<&str>, now: DateTime<Utc>) -> Result<Value, Fail> {
    let plan = load_plan(global, id)?;
    let projects: Vec<Value> = plan
        .get("projects")
        .and_then(Value::as_array)
        .expect("a sound plan has projects")
        .iter()
        .map(summarize)
        .collect();
    let until = plan
        .get("until")
        .and_then(Value::as_str)
        .expect("a sound plan has an end");
    let deadline = parse_moment(until).expect("a sound plan has an end");
    let left = js_round((deadline - now).num_milliseconds() as f64 / 60_000.0) as i64;
    let count = |state: &str| {
        projects
            .iter()
            .filter(|project| project_str(project, "state") == Some(state))
            .count() as i64
    };
    Ok(json!({
        "id": plan.get("id").cloned().unwrap_or(Value::Null),
        "ended": plan.get("ended").cloned().unwrap_or(Value::Bool(false)),
        "until": until,
        "untilLocal": clock_time(deadline),
        "leftMinutes": left,
        "parallel": plan.get("parallel").cloned().unwrap_or(json!(1)),
        "counts": {
            "waiting": count("waiting"),
            "running": count("running"),
            "finished": count("finished"),
            "blocked": count("blocked"),
        },
        "projects": projects,
    }))
}

const MOCKUP_RULE: &str = "This brief is a mockup, so the deadline and fill rules do not apply. It keeps its own short clock (`100x clock set +15m`), and the run is marked as a mockup. It still ends with `100x finish`, so the owner finds it on the report page.";

pub fn child_task(plan: &Value, project: &Value, resume: bool) -> String {
    let until = plan
        .get("until")
        .and_then(Value::as_str)
        .and_then(parse_moment)
        .map(clock_time)
        .unwrap_or_default();
    let dir = project_str(project, "dir").unwrap_or("");
    let mockup = project_str(project, "mode") == Some("mockup");
    let fill = plan.get("fill").is_some_and(truthy);
    let timing = if fill {
        format!(
            "Use all the time until {until}. Run `100x clock set {until} --fill` in the project after `100x init`. `100x finish` refuses until the work time is over, so after the first working version keep doing rounds from references/fill.md of the 100x skill. If the project still does not work at 80 percent of the time, call the 100x-wrapup skill. Then `100x finish`."
        )
    } else {
        format!(
            "Deadline {until}. Run `100x clock set {until}` in the project after `100x init`. When 20 percent of the time to the deadline is left and the run has not reached finish, stop the remaining stages and call the 100x-wrapup skill, then `100x finish`."
        )
    };
    let first = format!(
        "Call the {} skill on the brief in {dir}/brief.md, unattended. Work only in {dir}. Read the brief word for word.",
        if mockup { "100x-mockup" } else { "100x" }
    );
    let opening = if resume {
        if mockup {
            format!(
                "The first try at this mockup ended early. {first} The folder holds the brief and what the first try left, so build in it, and when `100x init` says an earlier run is here, run `100x init --fresh`."
            )
        } else {
            format!(
                "Resume the unfinished 100x run in {dir}. Call the 100x-continue skill and carry on from .100x/STATE.md. Do not run `100x init`."
            )
        }
    } else {
        format!("{first} The folder holds only the brief, so build in it.")
    };
    [
        opening,
        format!("Nobody is awake until {until}. Ask nothing. Decide, log the decision and keep going."),
        trust::BUILD_TASK_TRUST.to_owned(),
        if mockup {
            MOCKUP_RULE.to_owned()
        } else {
            timing
        },
        format!(
            "Never deploy to production. Never play audio. {}. Arm no watchdog, the thread that started you watches the night. Stop every dev server you start. These are rules for the run, not asks, so note them under Assumptions and keep them out of the Asks ledger.",
            if mockup {
                "Start no other agent"
            } else {
                "The judge of the review is the only other agent you start"
            }
        ),
        "End with the output of `100x finish` as your reply.".to_owned(),
    ]
    .join("\n")
}

/// How a child starts in Distill: the app's own subagent tool, in the child's folder.
fn start_route(dir: &str, target: Option<&Value>) -> String {
    let model = target
        .and_then(|target| target.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty());
    let model = model.map_or_else(String::new, |model| format!(", `model: \"{model}\"`"));
    format!(
        "Start it with the `spawn_subagent` tool, `subagent_type: \"general-purpose\"`, `cwd: \"{dir}\"`{model}, `background: true`."
    )
}

pub struct NextRequest<'a> {
    pub retry: Option<&'a str>,
    pub id: Option<&'a str>,
    pub now: DateTime<Utc>,
}

fn none(text: impl Into<String>) -> Value {
    json!({ "none": text.into() })
}

fn held(project: &Value, now: DateTime<Utc>) -> bool {
    project_str(project, "reservedAt")
        .filter(|reserved| !reserved.is_empty())
        .and_then(parse_moment)
        .is_some_and(|reserved| now - reserved < Duration::minutes(HOLD_MINUTES))
}

fn closed(status: &Value, plan: &Value, running: i64, at_once: Option<i64>) -> Option<Value> {
    let parallel = plan.get("parallel").and_then(Value::as_i64).unwrap_or(1);
    let most = at_once.map_or(parallel, |at_once| parallel.min(at_once));
    let left = status
        .get("leftMinutes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if plan.get("ended").is_some_and(truthy) {
        Some(none("this night has ended"))
    } else if left < MIN_START_MINUTES {
        Some(none(format!(
            "only {left} minutes left, too late to start another"
        )))
    } else if running >= most {
        Some(none(format!(
            "{running} running, the most at once is {most}"
        )))
    } else {
        None
    }
}

fn update<F>(global: &Path, id: Option<&str>, slug: &str, change: F) -> Result<Value, Fail>
where
    F: FnOnce(&mut Map<String, Value>),
{
    let mut plan = load_plan(global, id)?;
    let plan_id = plan
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let project = plan
        .get_mut("projects")
        .and_then(Value::as_array_mut)
        .expect("a sound plan has projects")
        .iter_mut()
        .find(|project| project_str(project, "slug") == Some(slug))
        .ok_or_else(|| {
            Fail::new(format!(
                "No project \"{slug}\" in {plan_id}. See `100x night status`."
            ))
        })?;
    change(
        project
            .as_object_mut()
            .expect("a sound project is an object"),
    );
    let project = project.clone();
    write_plan(global, &plan)?;
    Ok(project)
}

fn reserve(
    global: &Path,
    id: Option<&str>,
    hand_out: Value,
    now: DateTime<Utc>,
) -> Result<Value, Fail> {
    let slug = hand_out
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    update(global, id, &slug, |project| {
        project.insert("reservedAt".to_owned(), Value::String(iso(now)));
    })?;
    Ok(hand_out)
}

pub fn next_project(
    global: &Path,
    config: &Value,
    request: NextRequest<'_>,
) -> Result<Value, Fail> {
    let now = request.now;
    let plan = load_plan(global, request.id)?;
    let plan_id = plan
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let status = night_status(global, Some(&plan_id), now)?;
    let target = delegate::helper_target(config, "overnight", "overnight model")?;
    let at_once = config
        .get("subagents")
        .and_then(|subagents| subagents.get("atOnce"))
        .and_then(Value::as_i64);
    let projects = status
        .get("projects")
        .and_then(Value::as_array)
        .expect("a night status has projects");
    let make = |project: &Value, resume: bool| {
        let slug = project_str(project, "slug").unwrap_or("").to_owned();
        let dir = project_str(project, "dir").unwrap_or("").to_owned();
        let mut delegate_task = Map::new();
        delegate_task.insert(
            "title".to_owned(),
            Value::String(format!("100x night. {slug}")),
        );
        delegate_task.insert(
            "role".to_owned(),
            Value::String("implementation".to_owned()),
        );
        delegate_task.insert("isolation".to_owned(), Value::String("shared".to_owned()));
        delegate_task.insert("mode".to_owned(), Value::String("async".to_owned()));
        delegate_task.insert("target".to_owned(), target.clone().unwrap_or(Value::Null));
        delegate_task.insert(
            "task".to_owned(),
            Value::String(child_task(&plan, project, resume)),
        );
        json!({
            "slug": slug,
            "dir": dir,
            "attempt": project_i64(project, "attempts") + 1,
            "delegateTask": Value::Object(delegate_task),
            "startInCursor": start_route(&dir, target.as_ref()),
        })
    };
    if let Some(retry) = request.retry {
        let Some(project) = projects
            .iter()
            .find(|project| project_str(project, "slug") == Some(retry))
        else {
            return Err(Fail::new(format!(
                "No project \"{retry}\" in {plan_id}. See `100x night status`."
            )));
        };
        let state = project_str(project, "state").unwrap_or("");
        let attempts = project_i64(project, "attempts");
        if state == "finished" {
            return Ok(none("already finished"));
        }
        if state == "blocked" {
            return Ok(none(format!(
                "blocked: {}. A blocked project is not started again, even with --retry",
                project_str(project, "note").unwrap_or("")
            )));
        }
        if attempts >= MAX_ATTEMPTS {
            return Ok(none(format!(
                "already tried {attempts} times. Block it with `100x night block {retry} \"<why>\"`"
            )));
        }
        if held(project, now) {
            return Ok(none(format!(
                "a start for {retry} was handed out less than {HOLD_MINUTES} minutes ago and is not recorded yet. Run `100x night record {retry} <taskId>` for it, or wait"
            )));
        }
        let running = status
            .get("counts")
            .and_then(|counts| counts.get("running"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let waiting_held = projects
            .iter()
            .filter(|project| {
                project_str(project, "state") == Some("waiting") && held(project, now)
            })
            .count() as i64;
        let others = running - if state == "running" { 1 } else { 0 } + waiting_held;
        if let Some(shut) = closed(&status, &plan, others, at_once) {
            return Ok(shut);
        }
        let hand_out = make(project, true);
        return reserve(global, request.id, hand_out, now);
    }
    let handed_out = projects
        .iter()
        .filter(|project| project_str(project, "state") == Some("waiting") && held(project, now))
        .count() as i64;
    let running = status
        .get("counts")
        .and_then(|counts| counts.get("running"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if let Some(shut) = closed(&status, &plan, running + handed_out, at_once) {
        return Ok(shut);
    }
    let Some(project) = projects
        .iter()
        .find(|project| project_str(project, "state") == Some("waiting") && !held(project, now))
    else {
        return Ok(none(if handed_out > 0 {
            format!("{handed_out} handed out and not recorded yet")
        } else {
            "nothing is waiting".to_owned()
        }));
    };
    let hand_out = make(project, false);
    reserve(global, request.id, hand_out, now)
}

pub fn record_start(
    global: &Path,
    slug: &str,
    task_id: &str,
    id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Value, Fail> {
    update(global, id, slug, |project| {
        project.remove("reservedAt");
        project.insert("state".to_owned(), Value::String("running".to_owned()));
        project.insert("taskId".to_owned(), Value::String(task_id.to_owned()));
        project.insert("startedAt".to_owned(), Value::String(iso(now)));
        let attempts = project.get("attempts").and_then(Value::as_i64).unwrap_or(0);
        project.insert("attempts".to_owned(), json!(attempts + 1));
    })
}

pub fn block_project(
    global: &Path,
    slug: &str,
    note: &str,
    id: Option<&str>,
) -> Result<Value, Fail> {
    update(global, id, slug, |project| {
        project.insert("state".to_owned(), Value::String("blocked".to_owned()));
        project.insert("note".to_owned(), Value::String(note.to_owned()));
    })
}

pub fn end_night(global: &Path, id: Option<&str>) -> Result<Value, Fail> {
    let mut plan = load_plan(global, id)?;
    plan.as_object_mut()
        .expect("a plan is an object")
        .insert("ended".to_owned(), Value::Bool(true));
    write_plan(global, &plan)?;
    let plan_id = plan
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    night_status(global, Some(&plan_id), Utc::now())
}

fn clock_of(started: Option<&str>) -> String {
    started
        .and_then(parse_moment)
        .map(clock_time)
        .unwrap_or_else(|| "NaN:NaN".to_owned())
}

pub fn describe_night(status: &Value) -> String {
    let left_minutes = status
        .get("leftMinutes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let hours = left_minutes.max(0) / 60;
    let left = if left_minutes <= 0 {
        "time is up".to_owned()
    } else if hours > 0 {
        format!("{hours} h {} min left", left_minutes % 60)
    } else {
        format!("{left_minutes} min left")
    };
    let id = status.get("id").and_then(Value::as_str).unwrap_or("");
    let until_local = status
        .get("untilLocal")
        .and_then(Value::as_str)
        .unwrap_or("");
    let parallel = status.get("parallel").and_then(Value::as_i64).unwrap_or(0);
    let ended = status.get("ended").is_some_and(truthy);
    let mut lines = vec![format!(
        "Night {id} until {until_local}, {left}. Up to {parallel} at once.{}",
        if ended { " Ended." } else { "" }
    )];
    let counts = status.get("counts").cloned().unwrap_or_else(|| json!({}));
    let count = |state: &str| counts.get(state).and_then(Value::as_i64).unwrap_or(0);
    lines.push(format!(
        "{} finished, {} running, {} waiting, {} blocked.",
        count("finished"),
        count("running"),
        count("waiting"),
        count("blocked")
    ));
    for project in status
        .get("projects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let state = project_str(project, "state").unwrap_or("");
        let slug = project_str(project, "slug").unwrap_or("");
        let extra = match state {
            "finished" => format!(
                "{}. {}",
                verdict_say(project_str(project, "verdict").unwrap_or("unknown")),
                project_str(project, "title").unwrap_or("")
            ),
            "running" => format!(
                "attempt {}, started {}",
                project_i64(project, "attempts"),
                clock_of(project_str(project, "startedAt"))
            ),
            "blocked" => project_str(project, "note").unwrap_or("").to_owned(),
            _ => String::new(),
        };
        lines.push(
            format!(
                "{state:<8} {slug}{}  {extra}",
                if project_str(project, "mode") == Some("mockup") {
                    " (mockup)"
                } else {
                    ""
                }
            )
            .trim_end()
            .to_owned(),
        );
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn a_date_time_without_a_zone_is_read_as_local_time() {
        let local = Local
            .with_ymd_and_hms(2026, 12, 8, 7, 0, 0)
            .single()
            .expect("local time");
        assert_eq!(
            parse_moment("2026-12-08T07:00"),
            Some(local.with_timezone(&Utc))
        );
        // A plain date is UTC, as `Date.parse` reads one.
        assert_eq!(
            parse_moment("2026-12-08"),
            Some("2026-12-08T00:00:00Z".parse().expect("utc"))
        );
    }

    fn at(hours: u32) -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(2026, 11, 16, hours, 0, 0)
            .single()
            .expect("local time")
            .with_timezone(&Utc)
    }

    fn start(
        global: &Path,
        base: &Path,
        now: DateTime<Utc>,
        briefs: &[&str],
        mockups: &[&str],
        parallel: f64,
        at_once: Option<i64>,
        fill: bool,
    ) -> Result<Value, Fail> {
        start_night(
            global,
            StartNight {
                briefs: briefs.iter().map(|text| (*text).to_owned()).collect(),
                mockups: mockups.iter().map(|text| (*text).to_owned()).collect(),
                until: "+8h".to_owned(),
                parallel,
                at_once,
                base: base.to_path_buf(),
                fill,
                now,
            },
        )
    }

    fn config(at_once: i64) -> Value {
        json!({
            "overnight": { "provider": null, "model": null, "options": {} },
            "subagents": { "atOnce": at_once },
        })
    }

    fn next(global: &Path, config: &Value, retry: Option<&str>, now: DateTime<Utc>) -> Value {
        next_project(
            global,
            config,
            NextRequest {
                retry,
                id: None,
                now,
            },
        )
        .expect("next")
    }

    fn slugs(status: &Value) -> Vec<String> {
        status["projects"]
            .as_array()
            .expect("projects")
            .iter()
            .map(|project| project["slug"].as_str().expect("slug").to_owned())
            .collect()
    }

    #[test]
    fn start_makes_one_folder_per_brief_keeps_equal_briefs_apart_and_reads_the_wake_time() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        let plan = start(
            &global,
            &base,
            at(22),
            &[
                "An idle game about a lighthouse keeper",
                "A tiny budget tracker",
                "An idle game about a lighthouse keeper",
            ],
            &[],
            1.0,
            None,
            false,
        )
        .expect("start");
        assert_eq!(
            plan["id"].as_str().expect("id").len(),
            "night-20261116-2200".len()
        );
        let status = night_status(&global, None, at(22)).expect("status");
        assert_eq!(
            slugs(&status),
            [
                "idle-game-lighthouse-keeper",
                "tiny-budget-tracker",
                "idle-game-lighthouse-keeper-2"
            ]
        );
        assert_eq!(status["counts"]["waiting"], 3);
        assert_eq!(status["counts"]["running"], 0);
        assert_eq!(status["parallel"], 1);
        assert_eq!(status["leftMinutes"], 480);
        for project in status["projects"].as_array().expect("projects") {
            let brief = fs::read_to_string(
                Path::new(project["dir"].as_str().expect("dir")).join("brief.md"),
            )
            .expect("brief");
            assert!(brief.chars().any(|c| c.is_alphanumeric()));
        }
    }

    #[test]
    fn next_hands_out_children_up_to_the_limit_with_the_overnight_model() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(
            &global,
            &base,
            at(22),
            &[
                "An idle game about a lighthouse keeper",
                "A tiny budget tracker",
                "Third idea",
            ],
            &[],
            2.0,
            Some(2),
            false,
        )
        .expect("start");
        let config = json!({
            "overnight": { "provider": "p", "model": "night-model", "options": { "effort": "max" } },
            "subagents": { "atOnce": 2 },
        });
        let first = next(&global, &config, None, at(22));
        assert_eq!(first["slug"], "idle-game-lighthouse-keeper");
        let task = &first["delegateTask"];
        assert_eq!(task["title"], "100x night. idle-game-lighthouse-keeper");
        assert_eq!(task["role"], "implementation");
        assert_eq!(task["isolation"], "shared");
        assert_eq!(task["mode"], "async");
        assert_eq!(task["target"]["model"], "night-model");
        let text = task["task"].as_str().expect("task");
        assert!(text.contains("brief.md"));
        assert!(text.contains("Call the 100x skill on the brief"));
        assert!(text.contains("call the 100x-wrapup skill"));
        assert!(text.contains("Never deploy to production"));
        assert!(
            first["startInCursor"]
                .as_str()
                .expect("route")
                .contains("`spawn_subagent`")
        );
        record_start(
            &global,
            "idle-game-lighthouse-keeper",
            "task-1",
            None,
            at(22),
        )
        .expect("record");
        let second = next(&global, &config, None, at(22));
        assert_eq!(second["slug"], "tiny-budget-tracker");
        record_start(&global, "tiny-budget-tracker", "task-2", None, at(22)).expect("record");
        let shut = next(&global, &config, None, at(22));
        assert!(
            shut["none"]
                .as_str()
                .expect("none")
                .contains("2 running, the most at once is 2")
        );
    }

    #[test]
    fn a_mockup_child_has_its_own_rules_and_retries_as_a_mockup() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(
            &global,
            &base,
            at(22),
            &["A tiny budget tracker"],
            &["A pocket tip splitter"],
            2.0,
            Some(2),
            false,
        )
        .expect("start");
        let config = config(2);
        let normal = next(&global, &config, None, at(22));
        let text = normal["delegateTask"]["task"].as_str().expect("task");
        assert!(text.contains("The judge of the review is the only other agent you start"));
        assert!(!text.contains("mockup"));
        record_start(&global, "tiny-budget-tracker", "task-1", None, at(22)).expect("record");
        let mockup = next(&global, &config, None, at(22));
        let text = mockup["delegateTask"]["task"].as_str().expect("task");
        assert!(text.contains("Call the 100x-mockup skill on the brief"));
        assert!(text.contains("100x clock set +15m"));
        assert!(text.contains("It still ends with `100x finish`"));
        assert!(text.contains("Start no other agent"));
        assert!(!text.contains("100x-wrapup"));
        assert!(!text.contains("The judge of the review"));
        let status = describe_night(&night_status(&global, None, at(22)).expect("status"));
        assert!(status.contains("waiting  pocket-tip-splitter (mockup)"));
        record_start(&global, "pocket-tip-splitter", "task-2", None, at(22)).expect("record");
        let retry = next(&global, &config, Some("pocket-tip-splitter"), at(22));
        assert_eq!(retry["attempt"], 2);
        let text = retry["delegateTask"]["task"].as_str().expect("task");
        assert!(
            text.contains("The first try at this mockup ended early. Call the 100x-mockup skill")
        );
        assert!(text.contains("100x init --fresh"));
        assert!(text.contains("100x clock set +15m"));
        assert!(!text.contains("100x-continue"));
        assert!(!text.contains("STATE.md"));
        assert!(!text.contains("100x-wrapup"));
        assert!(!text.contains("The judge of the review"));
    }

    #[test]
    fn a_finished_prototype_frees_its_place_and_status_shows_its_verdict() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(
            &global,
            &base,
            at(22),
            &[
                "An idle game about a lighthouse keeper",
                "A tiny budget tracker",
                "An idle game about a lighthouse keeper",
            ],
            &[],
            2.0,
            Some(2),
            false,
        )
        .expect("start");
        let config = config(2);
        record_start(
            &global,
            "idle-game-lighthouse-keeper",
            "task-1",
            None,
            at(22),
        )
        .expect("record");
        record_start(&global, "tiny-budget-tracker", "task-2", None, at(22)).expect("record");
        let dir = next(&global, &config, None, at(22));
        assert_eq!(
            dir["none"].as_str().expect("none"),
            "2 running, the most at once is 2"
        );
        let base_dir = base.join("idle-game-lighthouse-keeper/.100x");
        fs::create_dir_all(&base_dir).expect("state");
        fs::write(base_dir.join("finished.json"), "{}").expect("finished");
        fs::write(
            base_dir.join("run.json"),
            r#"{"title":"Done thing","verdict":"ship"}"#,
        )
        .expect("run");
        let status = night_status(&global, None, at(22)).expect("status");
        assert_eq!(status["counts"]["waiting"], 1);
        assert_eq!(status["counts"]["running"], 1);
        assert_eq!(status["counts"]["finished"], 1);
        assert_eq!(status["projects"][0]["verdict"], "ship");
        assert_eq!(
            next(&global, &config, None, at(22))["slug"],
            "idle-game-lighthouse-keeper-2"
        );
        let text = describe_night(&status);
        assert!(text.contains("finished idle-game-lighthouse-keeper  ready to ship. Done thing"));
    }

    #[test]
    fn a_child_that_died_is_retried_once_then_blocked() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(
            &global,
            &base,
            at(22),
            &["An idle game about a lighthouse keeper"],
            &[],
            1.0,
            None,
            false,
        )
        .expect("start");
        let config = config(1);
        record_start(
            &global,
            "idle-game-lighthouse-keeper",
            "task-1",
            None,
            at(22),
        )
        .expect("record");
        let retry = next(
            &global,
            &config,
            Some("idle-game-lighthouse-keeper"),
            at(22),
        );
        assert_eq!(retry["attempt"], 2);
        let text = retry["delegateTask"]["task"].as_str().expect("task");
        assert!(text.contains("Resume the unfinished 100x run"));
        assert!(text.contains("Call the 100x-continue skill"));
        record_start(
            &global,
            "idle-game-lighthouse-keeper",
            "task-1b",
            None,
            at(22),
        )
        .expect("record");
        let again = next(
            &global,
            &config,
            Some("idle-game-lighthouse-keeper"),
            at(22),
        );
        assert!(
            again["none"]
                .as_str()
                .expect("none")
                .contains("already tried 2 times")
        );
        block_project(
            &global,
            "idle-game-lighthouse-keeper",
            "needs a paid key",
            None,
        )
        .expect("block");
        let blocked = next(
            &global,
            &config,
            Some("idle-game-lighthouse-keeper"),
            at(22),
        );
        assert!(blocked["none"].as_str().expect("none").starts_with(
            "blocked: needs a paid key. A blocked project is not started again, even with --retry"
        ));
        let status = night_status(&global, None, at(22)).expect("status");
        assert_eq!(status["counts"]["blocked"], 1);
        assert_eq!(status["projects"][0]["note"], "needs a paid key");
        assert!(
            record_start(&global, "nope", "x", None, at(22))
                .expect_err("unknown")
                .message
                .contains("No project")
        );
    }

    #[test]
    fn start_takes_the_next_free_name_and_says_so() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        fs::create_dir_all(base.join("my-app/src")).expect("existing");
        fs::write(base.join("my-app/brief.md"), "OWNER ORIGINAL BRIEF\n").expect("brief");
        fs::write(base.join("my-app/src/index.js"), "console.log(1)\n").expect("code");
        fs::create_dir_all(base.join("tiny-budget-tracker")).expect("empty");
        start(
            &global,
            &base,
            at(22),
            &["my app", "A tiny budget tracker"],
            &[],
            1.0,
            Some(1),
            false,
        )
        .expect("start");
        assert_eq!(
            fs::read_to_string(base.join("my-app/brief.md")).expect("brief"),
            "OWNER ORIGINAL BRIEF\n"
        );
        assert_eq!(
            fs::read_to_string(base.join("my-app-2/brief.md")).expect("brief"),
            "my app\n"
        );
        assert_eq!(
            fs::read_to_string(base.join("tiny-budget-tracker/brief.md")).expect("brief"),
            "A tiny budget tracker\n"
        );
        let status = night_status(&global, None, at(22)).expect("status");
        assert_eq!(slugs(&status), ["my-app-2", "tiny-budget-tracker"]);
        assert_eq!(status["projects"][0]["existed"], "my-app");
    }

    #[test]
    fn a_file_holds_several_briefs_separated_by_a_line_with_three_dashes() {
        assert_eq!(
            split_briefs("First idea\nwith two lines\n---\nSecond idea\n---\n\n"),
            ["First idea\nwith two lines", "Second idea"]
        );
    }

    #[test]
    fn start_refuses_a_missing_wake_time_no_briefs_a_short_night_and_a_bad_parallel() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        assert!(
            start(&global, &base, at(22), &[], &[], 1.0, None, false)
                .expect_err("no briefs")
                .message
                .contains("at least one brief")
        );
        let short = start_night(
            &global,
            StartNight {
                briefs: vec!["x".to_owned()],
                mockups: Vec::new(),
                until: "+30m".to_owned(),
                parallel: 1.0,
                at_once: None,
                base: base.clone(),
                fill: false,
                now: at(22),
            },
        )
        .expect_err("short");
        assert!(short.message.contains("at least 60 minutes"));
        assert!(
            start(&global, &base, at(22), &["x"], &[], 0.0, None, false)
                .expect_err("parallel")
                .message
                .contains("whole number")
        );
        assert!(
            night_status(&global, None, at(22))
                .expect_err("no plan")
                .message
                .contains("No night is planned")
        );
    }

    #[test]
    fn a_falsy_plan_file_reads_as_no_plan() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(night_dir(&global)).expect("night dir");
        fs::write(current_file(&global), "night-1").expect("current");
        for shape in ["null", "false", "0", "\"\""] {
            fs::write(plan_file(&global, "night-1"), shape).expect("plan");
            let error = night_status(&global, None, at(22)).expect_err(shape);
            assert!(
                error.message.contains("No night is planned"),
                "{shape}: {}",
                error.message
            );
        }
    }

    #[test]
    fn no_child_starts_in_the_last_hour() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start_night(
            &global,
            StartNight {
                briefs: vec!["one".to_owned()],
                mockups: Vec::new(),
                until: "07:00".to_owned(),
                parallel: 1.0,
                at_once: None,
                base: base.clone(),
                fill: false,
                now: at(22),
            },
        )
        .expect("start");
        let config = config(1);
        assert!(next(&global, &config, None, at(23))["slug"].is_string());
        let six_thirty = Local
            .with_ymd_and_hms(2026, 11, 17, 6, 30, 0)
            .single()
            .expect("local")
            .with_timezone(&Utc);
        let shut = next(&global, &config, None, six_thirty);
        assert!(
            shut["none"]
                .as_str()
                .expect("none")
                .contains("only 30 minutes left")
        );
    }

    #[test]
    fn the_subagent_cap_wins_over_a_bigger_parallel_ask() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(
            &global,
            &base,
            at(22),
            &["One idea"],
            &[],
            5.0,
            Some(1),
            false,
        )
        .expect("start");
        let status = night_status(&global, None, at(22)).expect("status");
        assert_eq!(status["parallel"], 1);
    }

    #[test]
    fn a_retry_is_a_start_like_any_other_and_does_not_count_against_itself() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(
            &global,
            &base,
            at(22),
            &[
                "An idle game about a lighthouse keeper",
                "A tiny budget tracker",
                "Third",
            ],
            &[],
            1.0,
            Some(1),
            false,
        )
        .expect("start");
        let config = config(1);
        record_start(
            &global,
            "idle-game-lighthouse-keeper",
            "task-1",
            None,
            at(22),
        )
        .expect("record");
        assert_eq!(
            next(
                &global,
                &config,
                Some("idle-game-lighthouse-keeper"),
                at(22)
            )["slug"],
            "idle-game-lighthouse-keeper"
        );
        assert!(
            next(
                &global,
                &config,
                Some("idle-game-lighthouse-keeper"),
                at(22)
            )["none"]
                .as_str()
                .expect("none")
                .contains("handed out less than 10 minutes ago and is not recorded yet")
        );
        record_start(
            &global,
            "idle-game-lighthouse-keeper",
            "task-1b",
            None,
            at(22),
        )
        .expect("record");
        record_start(&global, "tiny-budget-tracker", "task-2", None, at(22)).expect("record");
        assert!(
            next(&global, &config, Some("tiny-budget-tracker"), at(22))["none"]
                .as_str()
                .expect("none")
                .contains("1 running, the most at once is 1")
        );
        end_night(&global, None).expect("end");
        assert!(
            next(&global, &config, Some("tiny-budget-tracker"), at(22))["none"]
                .as_str()
                .expect("none")
                .contains("this night has ended")
        );
    }

    #[test]
    fn a_hand_out_is_held_for_ten_minutes_and_counts_against_the_cap() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start_night(
            &global,
            StartNight {
                briefs: vec!["one".to_owned()],
                mockups: Vec::new(),
                until: "07:00".to_owned(),
                parallel: 1.0,
                at_once: None,
                base,
                fill: false,
                now: at(22),
            },
        )
        .expect("start");
        let config = config(1);
        assert!(
            next(
                &global,
                &config,
                None,
                at(22)
                    .checked_add_signed(Duration::minutes(5))
                    .expect("time")
            )["slug"]
                .is_string()
        );
        let held_now = at(22)
            .checked_add_signed(Duration::minutes(9))
            .expect("time");
        assert!(
            next(&global, &config, None, held_now)["none"]
                .as_str()
                .expect("none")
                .contains("1 running, the most at once is 1")
        );
        let released = at(22)
            .checked_add_signed(Duration::minutes(20))
            .expect("time");
        assert!(next(&global, &config, None, released)["slug"].is_string());
    }

    #[test]
    fn a_plan_reads_lossily_so_one_bad_byte_does_not_hide_the_night() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(&global, &base, at(22), &["one"], &[], 1.0, None, false).expect("start");
        let id = night_status(&global, None, at(22)).expect("status")["id"]
            .as_str()
            .expect("id")
            .to_owned();
        let file = plan_file(&global, &id);
        let mut plan: Value = read_json(&file).expect("plan");
        plan["base"] = json!("PLACEHOLDER");
        let mut bytes = serde_json::to_vec(&plan).expect("json");
        let position = bytes
            .windows("PLACEHOLDER".len())
            .position(|window| window == b"PLACEHOLDER")
            .expect("placeholder");
        bytes.splice(position..position + "PLACEHOLDER".len(), [0xff]);
        fs::write(&file, bytes).expect("write");
        let status = night_status(&global, None, at(22)).expect("status");
        assert_eq!(slugs(&status), ["one"]);
    }

    #[test]
    fn a_plan_that_is_not_a_plan_says_which_file_and_starts_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let base = temp.path().join("folders");
        start(&global, &base, at(22), &["one"], &[], 1.0, None, false).expect("start");
        let file = plan_file(
            &global,
            night_status(&global, None, at(22)).expect("status")["id"]
                .as_str()
                .expect("id"),
        );
        let original: Value =
            serde_json::from_str(&fs::read_to_string(&file).expect("plan")).expect("json");
        let changes = [
            json!({ "projects": "x" }),
            json!({ "projects": null }),
            json!({ "projects": [{ "slug": "a", "state": "waiting", "attempts": 0 }] }),
            json!({ "until": "garbage" }),
            json!({ "parallel": "many" }),
            json!({ "projects": [{ "slug": "a", "dir": "/tmp/a", "attempts": 0 }] }),
            json!({ "projects": [{ "slug": "a", "dir": "/tmp/a", "state": "waiting" }] }),
            json!({ "projects": [{ "slug": "a", "dir": "/tmp/a", "state": "sleeping", "attempts": 0 }] }),
            json!({ "projects": [{ "slug": "", "dir": "/tmp/a", "state": "waiting", "attempts": 0 }] }),
            json!({ "projects": [{ "slug": "a", "dir": "/tmp/a", "state": "waiting", "attempts": -1 }] }),
        ];
        for change in changes {
            let mut broken = original.clone();
            for (key, value) in change.as_object().expect("change") {
                broken
                    .as_object_mut()
                    .expect("plan")
                    .insert(key.clone(), value.clone());
            }
            fs::write(&file, serde_json::to_string(&broken).expect("text")).expect("write");
            for error in [
                night_status(&global, None, at(22)),
                next_project(
                    &global,
                    &config(1),
                    NextRequest {
                        retry: Some("idle-game-lighthouse-keeper"),
                        id: None,
                        now: at(22),
                    },
                )
                .map(|_| json!(null)),
            ] {
                let error = error.expect_err("not a plan");
                assert!(
                    error
                        .message
                        .contains("is not a night plan this version wrote"),
                    "{}",
                    error.message
                );
            }
        }
    }
}
