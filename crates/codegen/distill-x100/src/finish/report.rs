// Modified for Distill by Samuel Fajreldines, 2026.
//! The run's report: the words the markdown file and the page share
//! (upstream `lib/report.mjs`).

use std::path::Path;

use serde_json::Value;

use super::checks::whole_number;
use crate::gallery::look_first::{look_first, look_tone, worst_reason};
use crate::gallery::page::{file_url, shell_word};
use crate::gallery::why_not::{Reason, SHORT, SHOWN, reason_text, reasons_for, shown_reasons};
use crate::project::must_not_break::{check_words, must_not_break_list};
use crate::project::{final_matrix, read_asks, run_rows, state_file};
use crate::runlog::runfile::modern;
use crate::words::{plural, verdict_say};
use crate::{config, git};

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn boolean(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

/// `String(value ?? '')` for the facts that are read as words.
fn string_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn present(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

fn bare(text: &str) -> String {
    let trimmed = text.trim();
    trimmed.strip_suffix('.').unwrap_or(trimmed).to_owned()
}

fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        _ => {
            let (last, rest) = items.split_last().expect("not empty");
            format!("{} and {last}", rest.join(", "))
        }
    }
}

fn reviewer(review: &Value) -> String {
    let model = text(review, "model");
    let suffix = if boolean(review, "solo") == Some(true) {
        ", the same model that built it. A solo run, so no other model looked"
    } else if boolean(review, "sameAsBuilder") == Some(true) {
        ", the same model that built it"
    } else {
        ""
    };
    format!("{model}{suffix}")
}

fn counts(review: &Value) -> i64 {
    review.get("flags").and_then(Value::as_i64).unwrap_or(0)
}

fn review_counts(review: &Value) -> String {
    let fixed = review.get("fixed").and_then(Value::as_i64).unwrap_or(0);
    let rejected = review.get("rejected").and_then(Value::as_i64).unwrap_or(0);
    let deferred = review.get("deferred").and_then(Value::as_i64).unwrap_or(0);
    format!(
        "{} flagged, {fixed} fixed{}{}",
        counts(review),
        if rejected > 0 {
            format!(", {rejected} rejected")
        } else {
            String::new()
        },
        if deferred > 0 {
            format!(", {deferred} deferred")
        } else {
            String::new()
        }
    )
}

/// `(minutes / 60).toFixed(1)` for a non-negative count: round the exact double to one
/// decimal, a tie to the larger digit, then drop a trailing `.0`.
fn hours_one_decimal(minutes: i64) -> String {
    let hours = minutes as f64 / 60.0;
    let exact = format!("{hours:.40}");
    let (whole, fraction) = exact.split_once('.').expect("decimal point");
    let digits = fraction.as_bytes();
    let mut tenths =
        whole.parse::<i128>().expect("whole hours") * 10 + i128::from(digits[0] - b'0');
    if digits.get(1).is_some_and(|digit| *digit >= b'5') {
        tenths += 1;
    }
    let hours = format!("{}.{}", tenths / 10, tenths % 10);
    hours.strip_suffix(".0").unwrap_or(&hours).to_owned()
}

fn work_text(work: &Value) -> String {
    let minutes = work.get("minutes").and_then(Value::as_i64).unwrap_or(0);
    let total = work
        .get("totalMinutes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let rounds = work.get("rounds").and_then(Value::as_i64).unwrap_or(0);
    let span = if minutes >= 90 {
        format!("{} h", hours_one_decimal(minutes))
    } else {
        format!("{minutes} min")
    };
    let total = if total >= 90 {
        format!("{} h", ((total as f64) / 60.0).round() as i64)
    } else {
        format!("{total} min")
    };
    let stopped = work
        .get("stoppedEarly")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(|text| format!(", stopped early: {}", bare(text)))
        .unwrap_or_default();
    format!(
        "{span} of {total} asked for, {}{stopped}",
        plural(rounds as usize, "round")
    )
}

fn work_line(work: Option<&Value>) -> Option<String> {
    work.filter(|work| !work.is_null())
        .map(|work| format!("Work: {}", work_text(work)))
}

fn last_word(review: &Value) -> &'static str {
    match review.pointer("/rounds/lastReady") {
        Some(Value::Bool(true)) => "ready to ship",
        Some(Value::Bool(false)) => "NOT ready to ship",
        _ => "the judge did not say",
    }
}

fn rounds_done(review: &Value) -> String {
    let rounds = &review["rounds"];
    let held = rounds.get("held").and_then(Value::as_i64).unwrap_or(0);
    let planned = rounds.get("planned").and_then(Value::as_i64).unwrap_or(0);
    let mut lenses: Vec<String> = Vec::new();
    for lens in rounds
        .get("lenses")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let name = lens.as_str().unwrap_or("").to_owned();
        if !lenses.contains(&name) {
            lenses.push(name);
        }
    }
    let usual = rounds
        .get("usual")
        .and_then(Value::as_i64)
        .map(|usual| format!(" (this project's setting is lower than the usual {usual})"))
        .unwrap_or_default();
    format!("{held} of {planned} done, on {}{usual}", listed(&lenses))
}

fn rounds_text(review: &Value) -> Option<String> {
    review
        .get("rounds")
        .filter(|rounds| rounds.is_object())
        .map(|_| {
            format!(
                "{}{}",
                rounds_done(review),
                match review.pointer("/rounds/lastReady") {
                    None | Some(Value::Null) => ", with no last word from the judge".to_owned(),
                    Some(_) => format!(", and the last word was {}", last_word(review)),
                }
            )
        })
}

fn rounds_line(review: &Value) -> Option<String> {
    rounds_text(review).map(|text| format!("Judge rounds: {text}"))
}

fn judged_by(review: &Value) -> Vec<String> {
    if boolean(review, "solo") == Some(true) || boolean(review, "sameAsBuilder") == Some(true) {
        vec![format!(
            "Judged by: the same model that built it{}",
            if boolean(review, "solo") == Some(true) {
                ". A solo run, so no other model looked"
            } else {
                ""
            }
        )]
    } else {
        Vec::new()
    }
}

fn rounds_chat(review: &Value) -> Vec<String> {
    let Some(rounds) = review.get("rounds").filter(|rounds| rounds.is_object()) else {
        return Vec::new();
    };
    let held = rounds.get("held").and_then(Value::as_i64).unwrap_or(0);
    let planned = rounds.get("planned").and_then(Value::as_i64).unwrap_or(0);
    let usual = rounds
        .get("usual")
        .and_then(Value::as_i64)
        .map(|usual| format!(" (this project's setting is lower than the usual {usual})"))
        .unwrap_or_default();
    let mut lenses: Vec<String> = Vec::new();
    for lens in rounds
        .get("lenses")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let name = lens.as_str().unwrap_or("").to_owned();
        if !lenses.contains(&name) {
            lenses.push(name);
        }
    }
    let mut lines = vec![format!(
        "Judge rounds: {held} of {planned} done{usual}{}",
        match rounds.get("lastReady") {
            None | Some(Value::Null) => ", with no last word from the judge".to_owned(),
            Some(_) => format!(", and the last word was {}", last_word(review)),
        }
    )];
    if !lenses.is_empty() {
        lines.push(format!("Looked at: {}", listed(&lenses)));
    }
    lines
}

fn polish_text(root: &Path, global: &Path, run: &Value) -> String {
    let raw = run.get("polishPasses");
    let done = match raw {
        Some(value) if !value.is_null() => js_number(Some(value)),
        _ => "0".to_owned(),
    };
    let done_value = raw.and_then(Value::as_f64).unwrap_or(0.0);
    let wanted = if text(run, "mode") == "mockup" {
        None
    } else {
        let key = if text(run, "verdict") == "dud" {
            "polish.dudPasses"
        } else {
            "polish.passes"
        };
        config::reported_usual(root, global, key)
            .ok()
            .flatten()
            .and_then(|value| whole_number(&value))
    };
    match wanted {
        Some(wanted) if done_value < wanted as f64 => format!("{done} of {wanted}"),
        _ => done,
    }
}

fn check_line(check: &Value) -> String {
    let words = check_words(check);
    let sentence = {
        let mut chars = words.sentence.chars();
        match chars.next() {
            Some(first) if first.is_ascii_uppercase() => {
                let rest = chars.as_str();
                if rest
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_lowercase())
                {
                    words.sentence.to_lowercase()
                } else {
                    words.sentence.clone()
                }
            }
            _ => words.sentence.clone(),
        }
    };
    let summary = bare(&string_of(check.get("summary")));
    format!(
        "Must not break: {} {sentence}{}",
        words.kind,
        if summary.is_empty() {
            String::new()
        } else {
            format!(" ({summary})")
        }
    )
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|")
        .replace('\u{feff}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// One line of prose. A byte order mark counts as a space, as JS `\s` does.
fn one_line(line: &str) -> String {
    line.chars()
        .map(|character| {
            if character == '\u{feff}' || character.is_control() || character.is_whitespace() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    pub text: String,
    pub tone: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRow {
    pub label: String,
    pub badge: Option<Badge>,
    pub text: String,
    pub link: Option<String>,
    pub link_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReportModel {
    pub run: Value,
    pub name: String,
    pub matrix: Option<Value>,
    pub asks: Vec<Value>,
    pub closed: usize,
    pub rows: Vec<crate::tsv::Row>,
    pub tags: Vec<String>,
    pub checks: Vec<Value>,
    pub alerts: Vec<String>,
    pub tone: &'static str,
    pub worst: Option<&'static str>,
    pub reasons: Vec<Reason>,
    pub table: Vec<CheckRow>,
    pub command: Option<String>,
}

pub(super) fn js_number(value: Option<&Value>) -> String {
    match value.and_then(Value::as_f64) {
        Some(number) if number.fract() == 0.0 => format!("{}", number as i64),
        Some(number) => number.to_string(),
        None => "undefined".to_owned(),
    }
}

fn stage_tags(root: &Path) -> Vec<String> {
    git::git(root, &["tag", "-l", "100x/*"])
        .unwrap_or_default()
        .lines()
        .filter(|tag| !tag.is_empty() && !tag.starts_with("100x/archive/"))
        .map(str::to_owned)
        .collect()
}

fn badge(text: &str, tone: &str) -> Badge {
    Badge {
        text: text.to_owned(),
        tone: tone.to_owned(),
    }
}

fn check_rows(
    root: &Path,
    global: &Path,
    run: &Value,
    matrix: Option<&Value>,
    checks: &[Value],
) -> Vec<CheckRow> {
    let not_yet = !present(run.get("verdict"));
    let mut rows = Vec::new();
    if checks.is_empty() {
        rows.push(CheckRow {
            label: "Must not break".to_owned(),
            badge: None,
            text: if not_yet {
                "Not recorded yet."
            } else {
                "No check recorded."
            }
            .to_owned(),
            link: None,
            link_text: None,
        });
    } else {
        for check in checks {
            let words = check_words(check);
            let text = match check.get("summary") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Number(number)) => number.to_string(),
                _ => String::new(),
            };
            rows.push(CheckRow {
                label: format!("Must not break, {}", words.kind),
                badge: Some(badge(
                    &words.sentence,
                    match words.outcome.as_str() {
                        "passed" => "ship",
                        "FAILED" => "dud",
                        _ => "fine",
                    },
                )),
                text,
                link: None,
                link_text: None,
            });
        }
    }
    match matrix {
        Some(matrix) => {
            let label = text(matrix, "label");
            let sheet = state_file(root, &["shots", label, "contact-sheet.html"]);
            let totals = matrix.get("totals");
            let broken = totals.and_then(|totals| totals.get("broken"));
            let weak = totals.and_then(|totals| totals.get("weak"));
            let badge_words = if broken.and_then(Value::as_f64).unwrap_or(0.0) > 0.0 {
                badge("Broken", "dud")
            } else if weak.and_then(Value::as_f64).unwrap_or(0.0) > 0.0 {
                badge("Weak", "fine")
            } else {
                badge("Clean", "ship")
            };
            let sizes = matrix.get("viewports").and_then(Value::as_u64).unwrap_or(0);
            let states = matrix.get("states").and_then(Value::as_u64).unwrap_or(0);
            let examined = matrix.get("examined").and_then(Value::as_u64).unwrap_or(0);
            rows.push(CheckRow {
                label: "Screen sizes".to_owned(),
                badge: Some(badge_words),
                text: format!(
                    "Broken {}, weak {} across {} and {}. {} looked at. Pictures in .100x/shots/{label}.",
                    js_number(broken),
                    js_number(weak),
                    plural(sizes as usize, "size"),
                    plural(states as usize, "state"),
                    plural(examined as usize, "element")
                ),
                link: sheet.exists().then(|| format!("shots/{label}/contact-sheet.html")),
                link_text: sheet.exists().then(|| "Open the contact sheet".to_owned()),
            });
        }
        None => {
            let skipped = run
                .get("matrixSkipped")
                .filter(|value| present(Some(value)));
            rows.push(CheckRow {
                label: "Screen sizes".to_owned(),
                badge: None,
                text: match skipped {
                    Some(value) => format!("Skipped, {}", string_of(Some(value))),
                    None if not_yet => "Not recorded yet.".to_owned(),
                    None => "Not run.".to_owned(),
                },
                link: None,
                link_text: None,
            });
        }
    }
    let review = run.get("review").unwrap_or(&Value::Null);
    if text(review, "status") == "reviewed" {
        let note = text(review, "note");
        rows.push(CheckRow {
            label: "Review".to_owned(),
            badge: None,
            text: format!(
                "{}. {}.{}",
                reviewer(review),
                review_counts(review),
                if note.is_empty() {
                    String::new()
                } else {
                    format!(" {note}")
                }
            ),
            link: None,
            link_text: None,
        });
    } else if not_yet {
        rows.push(CheckRow {
            label: "Review".to_owned(),
            badge: None,
            text: "Not recorded yet.".to_owned(),
            link: None,
            link_text: None,
        });
    } else {
        let note = text(review, "note");
        rows.push(CheckRow {
            label: "Review".to_owned(),
            badge: Some(badge("Unreviewed", "dud")),
            text: if note.is_empty() {
                "No reason given.".to_owned()
            } else {
                note.to_owned()
            },
            link: None,
            link_text: None,
        });
    }
    if let Some(rounds) = review.get("rounds").filter(|rounds| rounds.is_object()) {
        let judge = match rounds.get("lastReady") {
            Some(Value::Bool(true)) => Some(badge("Ready to ship", "ship")),
            Some(Value::Bool(false)) => Some(badge("Not ready to ship", "dud")),
            _ => Some(badge("No word", "fine")),
        };
        rows.push(CheckRow {
            label: "Judge rounds".to_owned(),
            badge: judge,
            text: rounds_done(review),
            link: None,
            link_text: None,
        });
    }
    rows.push(CheckRow {
        label: "Polish passes".to_owned(),
        badge: None,
        text: polish_text(root, global, run),
        link: None,
        link_text: None,
    });
    if let Some(work) = run.get("work").filter(|work| !work.is_null()) {
        rows.push(CheckRow {
            label: "Work".to_owned(),
            badge: None,
            text: work_text(work),
            link: None,
            link_text: None,
        });
    }
    if let Some(ship) = run.get("ship").filter(|ship| !ship.is_null()) {
        let preview = ship
            .get("preview")
            .and_then(Value::as_str)
            .unwrap_or("no preview deploy");
        let note = ship.get("note").and_then(Value::as_str).unwrap_or("");
        rows.push(CheckRow {
            label: "Ship".to_owned(),
            badge: None,
            text: format!(
                "{preview}{}",
                if note.is_empty() {
                    String::new()
                } else {
                    format!(". {note}")
                }
            ),
            link: None,
            link_text: None,
        });
    }
    rows
}

fn ask_list(root: &Path) -> Vec<Value> {
    read_asks(root)
        .get("asks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub fn report_model(root: &Path, global: &Path, run: &Value) -> ReportModel {
    let run = modern(run);
    let run = if run.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        run
    };
    let asks = ask_list(root);
    let matrix = final_matrix(root, global);
    let checks: Vec<Value> = must_not_break_list(Some(&run))
        .into_iter()
        .cloned()
        .collect();
    let check_refs: Vec<&Value> = checks.iter().collect();
    let entry = with_path(&run, root);
    let command = run
        .get("runCmd")
        .and_then(Value::as_str)
        .filter(|command| !command.trim().is_empty())
        .map(|command| format!("cd {} && {command}", shell_word(&root.to_string_lossy())));
    let closed = NumberOfAsks(&asks).closed();
    ReportModel {
        name: root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        closed,
        rows: run_rows(root),
        tags: stage_tags(root),
        alerts: look_first(&run, matrix.as_ref(), &check_refs),
        tone: look_tone(&run, matrix.as_ref(), &check_refs),
        worst: worst_reason(&run, matrix.as_ref(), &check_refs),
        reasons: reasons_for(&entry),
        table: check_rows(root, global, &run, matrix.as_ref(), &checks),
        matrix,
        asks,
        checks,
        command,
        run,
    }
}

struct NumberOfAsks<'a>(&'a [Value]);

impl NumberOfAsks<'_> {
    fn closed(&self) -> usize {
        self.0
            .iter()
            .filter(|ask| ask.get("status").and_then(Value::as_str) != Some("open"))
            .count()
    }
}

/// A run row with the folder it came from, as the reason readers expect.
pub fn with_path(run: &Value, root: &Path) -> Value {
    let mut entry = run.clone();
    if let Value::Object(map) = &mut entry {
        map.insert(
            "path".to_owned(),
            Value::String(root.to_string_lossy().into_owned()),
        );
    }
    entry
}

pub fn build_report(root: &Path, global: &Path, run: &Value) -> String {
    let model = report_model(root, global, run);
    let run = &model.run;
    let mut lines = vec![
        format!(
            "# {}",
            run.get("title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled")
        ),
        String::new(),
        text(run, "pitch").to_owned(),
        String::new(),
    ];
    let verdict = if present(run.get("verdict")) {
        verdict_say(text(run, "verdict"))
    } else {
        "unknown".to_owned()
    };
    lines.push(
        format!("Verdict: {verdict}. {}", text(run, "verdictWhy"))
            .trim()
            .to_owned(),
    );
    lines.push(String::new());
    if !model.alerts.is_empty() {
        lines.push(format!("Look first: {}", model.alerts.join(". ")));
        lines.push(String::new());
    }
    if !model.reasons.is_empty() {
        lines.push("Why not ready to ship:".to_owned());
        lines.push(String::new());
        for reason in &model.reasons {
            lines.push(format!("- {}", reason_text(reason, None)));
        }
        lines.push(String::new());
    }
    let moment = bare(text(run, "moment"));
    lines.push(format!(
        "The moment: {}",
        if moment.is_empty() {
            "not named"
        } else {
            &moment
        }
    ));
    lines.push(String::new());
    lines.push(format!(
        "Run: `{}`{}",
        if present(run.get("runCmd")) {
            text(run, "runCmd")
        } else {
            "unknown"
        },
        match run.get("url").and_then(Value::as_str) {
            Some(url) if !url.is_empty() => format!(", then open {url}"),
            _ => String::new(),
        }
    ));
    if let Some(steps) = run
        .get("tryFirst")
        .and_then(Value::as_array)
        .filter(|steps| !steps.is_empty())
    {
        lines.push(String::new());
        lines.push("Try first:".to_owned());
        lines.push(String::new());
        for (index, step) in steps.iter().enumerate() {
            lines.push(format!("{}. {}", index + 1, string_of(Some(step))));
        }
    }

    lines.push(String::new());
    lines.push("## Checks".to_owned());
    lines.push(String::new());
    let mut check_lines = Vec::new();
    check_lines.push(match model.matrix.as_ref() {
        Some(matrix) => {
            let totals = matrix.get("totals");
            let broken = totals
                .and_then(|totals| totals.get("broken"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let weak = totals
                .and_then(|totals| totals.get("weak"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let sizes = matrix.get("viewports").and_then(Value::as_u64).unwrap_or(0);
            let states = matrix.get("states").and_then(Value::as_u64).unwrap_or(0);
            let examined = matrix.get("examined").and_then(Value::as_u64).unwrap_or(0);
            format!(
                "Screen sizes: {broken} broken, {weak} weak across {} and {}, {} looked at, pictures in .100x/shots/{}",
                plural(sizes as usize, "size"),
                plural(states as usize, "state"),
                plural(examined as usize, "element"),
                text(matrix, "label")
            )
        }
        None => format!(
            "Screen sizes: {}",
            match run.get("matrixSkipped").filter(|value| present(Some(value))) {
                Some(value) => format!("skipped, {}", bare(&string_of(Some(value)))),
                None => "not run".to_owned(),
            }
        ),
    });
    if model.checks.is_empty() {
        check_lines.push("Must not break: no check recorded".to_owned());
    }
    for check in &model.checks {
        check_lines.push(check_line(check));
    }
    let review = run.get("review").unwrap_or(&Value::Null);
    if text(review, "status") == "reviewed" {
        let note = text(review, "note");
        check_lines.push(format!(
            "Review ({}): {}{}",
            reviewer(review),
            review_counts(review),
            if note.is_empty() {
                String::new()
            } else {
                format!(". {}", bare(note))
            }
        ));
    } else {
        let note = text(review, "note");
        check_lines.push(format!(
            "Review: UNREVIEWED{}",
            if note.is_empty() {
                String::new()
            } else {
                format!(", {}", bare(note))
            }
        ));
    }
    if let Some(line) = rounds_line(review) {
        check_lines.push(line);
    }
    check_lines.push(format!("Polish passes: {}", polish_text(root, global, run)));
    if let Some(line) = work_line(run.get("work")) {
        check_lines.push(line);
    }
    if let Some(ship) = run.get("ship").filter(|ship| !ship.is_null()) {
        let preview = ship
            .get("preview")
            .and_then(Value::as_str)
            .unwrap_or("no preview deploy");
        let note = ship.get("note").and_then(Value::as_str).unwrap_or("");
        check_lines.push(format!(
            "Ship: {preview}{}",
            if note.is_empty() {
                String::new()
            } else {
                format!(", {}", bare(note))
            }
        ));
    }
    for line in check_lines {
        lines.push(format!("- {line}"));
    }

    if !model.asks.is_empty() {
        lines.push(String::new());
        lines.push("## Asks".to_owned());
        lines.push(String::new());
        lines.push(format!("{} of {} closed.", model.closed, model.asks.len()));
        lines.push(String::new());
        for ask in &model.asks {
            let status = text(ask, "status");
            lines.push(format!(
                "- {}. {}",
                match status {
                    "done" => "done",
                    "dropped" => "dropped",
                    _ => "OPEN",
                },
                text(ask, "text")
            ));
        }
    }

    if let Some(features) = run
        .get("features")
        .and_then(Value::as_array)
        .filter(|features| !features.is_empty())
    {
        lines.push(String::new());
        lines.push("## Features and how to cut them".to_owned());
        lines.push(String::new());
        lines.push("| Feature | Cut hint |".to_owned());
        lines.push("|---|---|".to_owned());
        for feature in features {
            lines.push(format!(
                "| {} | {} |",
                cell(text(feature, "name")),
                cell(text(feature, "cutHint"))
            ));
        }
    }
    if let Some(asks) = run
        .get("nextAsks")
        .and_then(Value::as_array)
        .filter(|asks| !asks.is_empty())
    {
        lines.push(String::new());
        lines.push("## Next likely asks".to_owned());
        lines.push(String::new());
        for ask in asks {
            lines.push(format!("- {}", string_of(Some(ask))));
        }
    }

    if !model.rows.is_empty() {
        lines.push(String::new());
        lines.push("## Trail".to_owned());
        lines.push(String::new());
        lines.push(format!(
            "{} decisions in `.100x/decisions.tsv`. Last {} below.",
            model.rows.len(),
            model.rows.len().min(10)
        ));
        lines.push(String::new());
        for row in model
            .rows
            .iter()
            .rev()
            .take(10)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            lines.push(format!(
                "- {}. {} ({})",
                row.get("phase").map(String::as_str).unwrap_or(""),
                row.get("decision").map(String::as_str).unwrap_or(""),
                row.get("result").map(String::as_str).unwrap_or("")
            ));
        }
    }
    if !model.tags.is_empty() {
        lines.push(String::new());
        lines.push(format!("Stage tags. {}", model.tags.join(", ")));
    }
    format!("{}\n", lines.join("\n"))
}

/// The report page the gallery rebuilds from a run folder.
pub fn html_for(root: &Path, global: &Path, run: &Value) -> String {
    let model = report_model(root, global, run);
    let hero_name = run
        .get("heroRel")
        .and_then(Value::as_str)
        .and_then(|path| Path::new(path).file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let hero_exists = hero_name
        .as_ref()
        .is_some_and(|name| state_file(root, &[name]).exists());
    let gallery = global.join("morning").join("index.html");
    super::html::render(
        &model,
        &file_url(&gallery),
        hero_name.as_deref().filter(|_| hero_exists),
        hero_name.is_some() && !hero_exists,
    )
}

fn list_block(label: &str, items: &[String]) -> Vec<String> {
    if items.is_empty() {
        Vec::new()
    } else {
        let mut out = vec![format!("{label}:")];
        out.extend(items.iter().cloned());
        out
    }
}

/// The final message: one question at a time, in blocks with a blank line between them.
pub fn chat_summary(entry: &Value, global: &Path) -> String {
    let entry = modern(entry);
    let matrix = entry.get("matrix").filter(|matrix| !matrix.is_null());
    let alerts = {
        let checks: Vec<Value> = must_not_break_list(Some(&entry))
            .into_iter()
            .cloned()
            .collect();
        let refs: Vec<&Value> = checks.iter().collect();
        look_first(&entry, matrix, &refs)
    };
    let reasons = reasons_for(&entry);
    let shown = shown_reasons(&reasons, SHOWN);
    let _ = global;
    let mut reason_items: Vec<String> = shown
        .first
        .iter()
        .enumerate()
        .map(|(index, reason)| format!("{}) {}", index + 1, reason_text(reason, Some(SHORT))))
        .collect();
    if shown.more > 0 {
        reason_items.push(format!("and {} more in the report", shown.more));
    }
    let review = entry.get("review").unwrap_or(&Value::Null);
    let mut checks_block = Vec::new();
    for check in must_not_break_list(Some(&entry)) {
        checks_block.push(check_line(check));
    }
    if text(review, "status") == "reviewed" {
        checks_block.push(format!(
            "Review ({}): {}",
            text(review, "model"),
            review_counts(review)
        ));
        checks_block.extend(judged_by(review));
    } else {
        checks_block.push(format!(
            "Review: UNREVIEWED, {}",
            bare(text(review, "note"))
        ));
    }
    checks_block.extend(rounds_chat(review));
    checks_block.push(match matrix {
        Some(matrix) => {
            let totals = matrix.get("totals");
            format!(
                "Screen sizes: {} broken, {} weak, {} and {} checked",
                js_number(totals.and_then(|totals| totals.get("broken"))),
                js_number(totals.and_then(|totals| totals.get("weak"))),
                plural(
                    matrix.get("viewports").and_then(Value::as_u64).unwrap_or(0) as usize,
                    "size"
                ),
                plural(
                    matrix.get("examined").and_then(Value::as_u64).unwrap_or(0) as usize,
                    "element"
                )
            )
        }
        None => format!(
            "Screen sizes: {}",
            match entry
                .get("matrixSkipped")
                .filter(|value| present(Some(value)))
            {
                Some(value) => format!("skipped, {}", bare(&string_of(Some(value)))),
                None => "not run".to_owned(),
            }
        ),
    });
    let asks = entry.get("asks");
    if let Some(total) = asks
        .and_then(|asks| asks.get("total"))
        .and_then(Value::as_u64)
        && total > 0
    {
        checks_block.push(format!(
            "Asks: {} of {total} closed",
            asks.and_then(|asks| asks.get("closed"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ));
    }
    if let Some(line) = work_line(entry.get("work")) {
        checks_block.push(line);
    }

    let mut go_block = vec![
        format!("The moment: {}", bare(text(&entry, "moment"))),
        format!("Run: {}", text(&entry, "runCmd")),
    ];
    if let Some(url) = entry
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
    {
        go_block.push(format!("Open: {url}"));
    }
    let steps: Vec<String> = entry
        .get("tryFirst")
        .and_then(Value::as_array)
        .map(|steps| {
            steps
                .iter()
                .map(|step| bare(&string_of(Some(step))))
                .filter(|step| !step.is_empty())
                .enumerate()
                .map(|(index, step)| format!("{}) {step}", index + 1))
                .collect()
        })
        .unwrap_or_default();
    go_block.extend(list_block("Try first", &steps));

    let mut top_block = vec![format!(
        "{}: {}.",
        text(&entry, "title"),
        verdict_say(text(&entry, "verdict"))
    )];
    if present(entry.get("verdictWhy")) {
        top_block.push(text(&entry, "verdictWhy").to_owned());
    }
    if !alerts.is_empty() {
        top_block.push(format!("Look first: {}", alerts.join(". ")));
    }
    top_block.extend(list_block("Why not ready to ship", &reason_items));

    let mut tail_block = vec![format!(
        "Report: {}",
        file_url(
            &Path::new(text(&entry, "path"))
                .join(".100x")
                .join("REPORT.html")
        )
    )];
    if let Some(next) = entry
        .get("nextAsks")
        .and_then(Value::as_array)
        .filter(|next| !next.is_empty())
    {
        let shown: Vec<String> = next
            .iter()
            .take(3)
            .map(|ask| string_of(Some(ask)))
            .collect();
        tail_block.push(format!(
            "Next likely asks: {}{}",
            shown.join("; "),
            if next.len() > 3 {
                format!("; and {} more in the report", next.len() - 3)
            } else {
                String::new()
            }
        ));
    }

    let blocks = [top_block, go_block, checks_block, tail_block];
    blocks
        .iter()
        .filter(|block| !block.is_empty())
        .map(|block| {
            block
                .iter()
                .map(|line| one_line(line))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn work(minutes: i64) -> Value {
        json!({ "minutes": minutes, "totalMinutes": 0, "rounds": 1 })
    }

    #[test]
    fn a_byte_order_mark_reads_as_a_space_in_a_cell_and_a_line() {
        assert_eq!(cell("a\u{feff}b | c"), "a b \\| c");
        assert_eq!(one_line("a\u{feff}b"), "a b");
    }

    #[test]
    fn a_check_sentence_is_lowercased_whole_when_it_starts_a_sentence() {
        assert_eq!(
            check_line(&json!({ "kind": "check", "status": "notRun" })),
            "Must not break: check notrun"
        );
    }

    #[test]
    fn work_hours_round_like_javascript() {
        assert_eq!(work_text(&work(99)), "1.6 h of 0 min asked for, 1 round");
        assert_eq!(work_text(&work(117)), "1.9 h of 0 min asked for, 1 round");
        assert_eq!(work_text(&work(123)), "2 h of 0 min asked for, 1 round");
        assert_eq!(work_text(&work(129)), "2.1 h of 0 min asked for, 1 round");
    }

    #[test]
    fn a_usual_round_count_is_said_even_when_grind_planned_as_many() {
        let review = json!({
            "rounds": {"held": 5, "planned": 5, "usual": 5, "lenses": ["code", "ship"]}
        });
        assert!(
            rounds_done(&review).contains("lower than the usual 5"),
            "{}",
            rounds_done(&review)
        );
        assert!(
            rounds_chat(&review)[0].contains("lower than the usual 5"),
            "{:?}",
            rounds_chat(&review)
        );
    }

    #[test]
    fn a_fractional_polish_pass_count_is_printed_as_written() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let global = temp.path().join("global");
        std::fs::create_dir_all(&root).expect("root");
        let run = json!({"polishPasses": 2.5, "mode": "standard", "verdict": "ship"});
        assert_eq!(polish_text(&root, &global, &run), "2.5 of 3");
        let missing = json!({"mode": "standard", "verdict": "ship"});
        assert_eq!(polish_text(&root, &global, &missing), "0 of 3");
    }

    #[test]
    fn hours_match_javascript_to_fixed() {
        for (minutes, hours) in [
            (15, "0.3"),
            (45, "0.8"),
            (90, "1.5"),
            (99, "1.6"),
            (105, "1.8"),
            (117, "1.9"),
            (123, "2"),
            (129, "2.1"),
            (135, "2.3"),
        ] {
            assert_eq!(hours_one_decimal(minutes), hours, "{minutes} minutes");
        }
    }
}
