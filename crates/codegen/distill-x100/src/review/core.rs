// Modified for Distill by Samuel Fajreldines, 2026.
//! Findings, triage and how a judge is started (upstream `lib/review.mjs`).

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};
use serde_json::{Map, Value, json};

use super::rounds::{self, TriageOutcome, TriageSummary};
use super::{LOOP_MINUTES, delegate, models};
use crate::runlog::clock;
use crate::{Fail, config};

pub const SEVERITIES: [&str; 4] = ["blocker", "major", "minor", "nit"];
pub const MIN_JUDGE_MINUTES: i64 = 15;
const FINISH_MARGIN_MINUTES: i64 = 5;
const DASHES: &str = "\u{2013}\u{2014}";

static BRACKET_SEVERITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)[\[(]\s*({})\s*[\])]", SEVERITIES.join("|")))
        .expect("bracket severity")
});
static LEADING_SEVERITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^[\s:.|*{DASHES}-]*({})(?-u:\b)\s*(?:[:.|{DASHES}-]|$)",
        SEVERITIES.join("|")
    ))
    .expect("leading severity")
});
static FINDING_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:#{1,4}\s+|\s*[-*]\s+)\**(F[0-9]+)(?-u:\b)\**([^\r\n]*)$")
        .expect("finding line")
});
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(#{1,4})\s").expect("heading"));
static OTHER_SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^#{1,4}\s+(?:earlier findings|what is good|verdict)(?-u:\b)")
        .expect("other section")
});
static DETAIL_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:[-*]\s+)?\**(Where|Evidence)\**\s*:([^\r\n]*)$").expect("detail line")
});
static FIX_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*(?:[-*]\s+)?\**Fix\**\s*:").expect("fix line"));
static TRIAGE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^\s*(?:[-*]\s*)?\**(F[0-9]+)\**\s*[:.{DASHES}-]?\s*\**(accept|accepted|reject|rejected|defer|deferred)\**(?-u:\b)[\s.:{DASHES}-]*([^\r\n]*)$"
    ))
    .expect("triage line")
});
static NO_FINDINGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^[^0-9A-Za-z_]*no findings(?-u:\b)").expect("no findings"));
static CHECKABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)`[^`]+`|(?-u:\b)[0-9a-f]{7,40}(?-u:\b)|(?-u:[\w@.-]+)/(?-u:[\w@./-]+)|(?-u:\b[\w-]+\.[a-z][a-z0-9]{0,5}\b)|[0-9]",
    )
    .expect("checkable")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub r#where: Option<String>,
    pub evidence: Option<String>,
    detail_order: Vec<String>,
}

impl Serialize for Finding {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("severity", &self.severity)?;
        map.serialize_entry("title", &self.title)?;
        for key in &self.detail_order {
            match key.as_str() {
                "where" => {
                    if let Some(value) = &self.r#where {
                        map.serialize_entry("where", value)?;
                    }
                }
                _ => {
                    if let Some(value) = &self.evidence {
                        map.serialize_entry("evidence", value)?;
                    }
                }
            }
        }
        map.end()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedFindings {
    pub findings: Vec<Finding>,
    pub warnings: Vec<String>,
}

/// Upstream reads these files as text, so a byte that is not UTF-8 becomes U+FFFD and never hides the rest.
fn read_text(file: &Path) -> String {
    fs::read(file)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// Each finding is a heading or bullet that starts with its id, and a severity word that may be missing.
pub fn parse_findings(text: &str) -> ParsedFindings {
    let mut parsed = ParsedFindings::default();
    let mut seen: Vec<String> = Vec::new();
    let mut skip_level = 0usize;
    let mut current: Option<usize> = None;
    let mut waiting: Option<String> = None;

    for line in text.split('\n') {
        let heading = HEADING.captures(line).map(|hit| hit[1].len());
        if let Some(level) = heading {
            if OTHER_SECTION.is_match(line) {
                skip_level = level;
            } else if level <= skip_level {
                skip_level = 0;
            }
        }
        if skip_level > 0 {
            current = None;
            continue;
        }
        let Some(hit) = FINDING_LINE.captures(line) else {
            if heading.is_some() {
                current = None;
            } else if let Some(index) = current {
                if let Some(detail) = DETAIL_LINE.captures(line) {
                    let key = detail[1].to_lowercase();
                    let said = detail[2].trim_start_matches([' ', '\t', '*']).trim();
                    waiting = None;
                    let finding = &mut parsed.findings[index];
                    let missing = if key == "where" {
                        finding.r#where.is_none()
                    } else {
                        finding.evidence.is_none()
                    };
                    if missing {
                        if said.is_empty() {
                            waiting = Some(key);
                        } else {
                            if key == "where" {
                                finding.r#where = Some(said.to_owned());
                            } else {
                                finding.evidence = Some(said.to_owned());
                            }
                            finding.detail_order.push(key);
                        }
                    }
                } else if waiting.is_some() && !line.trim().is_empty() {
                    if !FIX_LINE.is_match(line) {
                        let key = waiting.clone().unwrap_or_default();
                        let finding = &mut parsed.findings[index];
                        if key == "where" {
                            finding.r#where = Some(line.trim().to_owned());
                        } else {
                            finding.evidence = Some(line.trim().to_owned());
                        }
                        finding.detail_order.push(key);
                    }
                    waiting = None;
                }
            }
            continue;
        };
        let id = hit[1].to_owned();
        let rest = &hit[2];
        waiting = None;
        if seen.contains(&id) {
            parsed.warnings.push(format!(
                "{id} appears more than once in findings.md, only the first counts"
            ));
            current = None;
            continue;
        }
        seen.push(id.clone());
        let word = BRACKET_SEVERITY
            .captures(rest)
            .or_else(|| LEADING_SEVERITY.captures(rest));
        if word.is_none() {
            parsed.warnings.push(format!(
                "{id} has no severity word, so it counts as a blocker. The reviewer writes \"## {id} [blocker|major|minor|nit] Title\""
            ));
        }
        let severity = word
            .as_ref()
            .map(|hit| hit[1].to_lowercase())
            .unwrap_or_else(|| "blocker".to_owned());
        let mut title = match &word {
            Some(hit) => rest.replacen(hit.get(0).map_or("", |m| m.as_str()), " ", 1),
            None => rest.to_owned(),
        };
        title.retain(|c| !matches!(c, '[' | ']' | '(' | ')' | '*' | '`'));
        let leading = format!("^[\\s:.|{DASHES}-]+");
        if let Ok(re) = Regex::new(&leading) {
            title = re.replace(&title, "").into_owned();
        }
        let title = title.trim().to_owned();
        parsed.findings.push(Finding {
            id,
            severity,
            title: if title.is_empty() {
                "(no title)".to_owned()
            } else {
                title
            },
            r#where: None,
            evidence: None,
            detail_order: Vec::new(),
        });
        current = Some(parsed.findings.len() - 1);
    }
    parsed
}

/// A reason has to point at something a reader can check.
pub fn points_at_something(text: &str) -> bool {
    CHECKABLE.is_match(text)
}

pub fn reason_problem(decision: &str, reason: &str) -> Option<String> {
    let minimum = match decision {
        "accept" => 15,
        "reject" => 25,
        _ => 15,
    };
    if reason.encode_utf16().count() < minimum {
        return Some(format!(
            "needs a reason of at least {minimum} characters. Got \"{reason}\""
        ));
    }
    if decision != "defer" && !CHECKABLE.is_match(reason) {
        return Some(format!(
            "needs a reason that points at something checkable, like a commit hash, a file path, a command in backticks or a number. Got \"{reason}\""
        ));
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageEntry {
    pub decision: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedTriage {
    pub entries: Vec<(String, TriageEntry)>,
    pub errors: Vec<String>,
}

impl ParsedTriage {
    pub fn get(&self, id: &str) -> Option<&TriageEntry> {
        self.entries
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, entry)| entry)
    }

    fn set(&mut self, id: String, entry: TriageEntry) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(key, _)| *key == id) {
            *existing = entry;
        } else {
            self.entries.push((id, entry));
        }
    }
}

/// Triage lines accept the ways a model writes them.
pub fn parse_triage(text: &str) -> ParsedTriage {
    let mut parsed = ParsedTriage::default();
    for line in text.split('\n') {
        let Some(hit) = TRIAGE_LINE.captures(line) else {
            continue;
        };
        let id = hit[1].to_uppercase();
        let word = hit[2].to_lowercase();
        let decision = match word.as_str() {
            "accepted" => "accept",
            "rejected" => "reject",
            "deferred" => "defer",
            other => other,
        };
        let reason = hit[3].trim().to_owned();
        if parsed.get(&id).is_some() {
            parsed
                .errors
                .push(format!("{id} is triaged twice in triage.md"));
        }
        parsed.set(
            id,
            TriageEntry {
                decision: decision.to_owned(),
                reason,
            },
        );
    }
    parsed
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageRow {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub r#where: Option<String>,
    pub evidence: Option<String>,
    pub decision: Option<String>,
    pub reason: String,
    detail_order: Vec<String>,
}

impl Serialize for TriageRow {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("severity", &self.severity)?;
        map.serialize_entry("title", &self.title)?;
        for key in &self.detail_order {
            match key.as_str() {
                "where" => {
                    if let Some(value) = &self.r#where {
                        map.serialize_entry("where", value)?;
                    }
                }
                _ => {
                    if let Some(value) = &self.evidence {
                        map.serialize_entry("evidence", value)?;
                    }
                }
            }
        }
        map.serialize_entry("decision", &self.decision)?;
        map.serialize_entry("reason", &self.reason)?;
        map.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub flags: usize,
    pub accepted: usize,
    pub rejected: usize,
    pub deferred: usize,
    pub untriaged: usize,
    #[serde(rename = "bySeverity")]
    pub by_severity: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TriageCheck {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub findings: Vec<Finding>,
    pub rows: Vec<TriageRow>,
    pub summary: Option<Summary>,
}

impl TriageCheck {
    pub fn outcome(&self) -> TriageOutcome {
        TriageOutcome {
            errors: self.errors.clone(),
            summary: self.summary.as_ref().map(|summary| TriageSummary {
                flags: summary.flags as i64,
                accepted: summary.accepted as i64,
                rejected: summary.rejected as i64,
                deferred: summary.deferred as i64,
                by_severity: Value::Object(summary.by_severity.clone()),
            }),
        }
    }
}

/// The check `finish` and `status` run over the reviewer's files.
pub fn check_triage(root: &Path) -> TriageCheck {
    let where_ = rounds::findings_file(root);
    if !where_.exists() {
        return TriageCheck {
            errors: vec![
                "no findings file at .100x/review/findings.md. The reviewer has not written it."
                    .to_owned(),
            ],
            ..TriageCheck::default()
        };
    }
    let text = read_text(&where_);
    let parsed = parse_findings(&text);
    let mut errors = Vec::new();
    let warnings = parsed.warnings.clone();
    if parsed.findings.is_empty() && !NO_FINDINGS.is_match(&text) {
        errors.push(
            "findings.md has no findings (F1, F2 and so on) and no \"No findings\" line. Treat the review as unfinished."
                .to_owned(),
        );
    }
    let triage = match fs::read(rounds::triage_file(root)) {
        Ok(bytes) => parse_triage(&String::from_utf8_lossy(&bytes)),
        Err(_) => ParsedTriage::default(),
    };
    errors.extend(triage.errors.iter().cloned());

    let known: Vec<&str> = parsed
        .findings
        .iter()
        .map(|finding| finding.id.as_str())
        .collect();
    for (id, _) in &triage.entries {
        if !known.contains(&id.as_str()) {
            errors.push(format!(
                "triage.md mentions {id}, which is not in findings.md"
            ));
        }
    }

    let mut rows = Vec::new();
    for finding in &parsed.findings {
        let entry = triage.get(&finding.id);
        rows.push(TriageRow {
            id: finding.id.clone(),
            severity: finding.severity.clone(),
            title: finding.title.clone(),
            r#where: finding.r#where.clone(),
            evidence: finding.evidence.clone(),
            decision: entry.map(|entry| entry.decision.clone()),
            reason: entry.map(|entry| entry.reason.clone()).unwrap_or_default(),
            detail_order: finding.detail_order.clone(),
        });
    }
    let untriaged: Vec<String> = rows
        .iter()
        .filter(|row| row.decision.is_none())
        .map(|row| row.id.clone())
        .collect();
    if !untriaged.is_empty() {
        errors.push(format!(
            "no triage for {}. Write \"<id> accept|reject|defer. reason\" in .100x/review/triage.md.",
            untriaged.join(", ")
        ));
    }
    for row in rows.iter().filter(|row| row.decision.is_some()) {
        if let Some(problem) = reason_problem(row.decision.as_deref().unwrap_or(""), &row.reason) {
            errors.push(format!(
                "{} {} {problem}",
                row.id,
                row.decision.as_deref().unwrap_or("")
            ));
        }
    }
    for row in rows
        .iter()
        .filter(|row| row.severity == "blocker" && row.decision.as_deref() == Some("defer"))
    {
        errors.push(format!(
            "{} is a blocker and cannot be deferred. Fix it or reject it with evidence.",
            row.id
        ));
    }

    let count = |decision: &str| {
        rows.iter()
            .filter(|row| row.decision.as_deref() == Some(decision))
            .count()
    };
    let mut by_severity = Map::new();
    for severity in SEVERITIES {
        by_severity.insert(
            severity.to_owned(),
            json!(rows.iter().filter(|row| row.severity == severity).count()),
        );
    }
    let summary = Summary {
        flags: rows.len(),
        accepted: count("accept"),
        rejected: count("reject"),
        deferred: count("defer"),
        untriaged: untriaged.len(),
        by_severity,
    };
    TriageCheck {
        errors,
        warnings,
        findings: parsed.findings,
        rows,
        summary: Some(summary),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JudgeRoom {
    pub minutes: i64,
    pub no_room: bool,
    pub left: Option<i64>,
}

fn number(value: Option<&Value>) -> i64 {
    value.and_then(Value::as_i64).unwrap_or(0)
}

/// How long the judge gets: at most `review.timeoutMinutes`, and less when a clock is running.
pub fn judge_room(root: &Path, config: &Value, now: DateTime<Utc>) -> JudgeRoom {
    let wanted = number(
        config
            .get("review")
            .and_then(|review| review.get("timeoutMinutes")),
    );
    let status = clock::clock_status(root, now);
    let state = status.get("state").and_then(Value::as_str).unwrap_or("");
    if state == "none" || state == "unreadable" {
        return JudgeRoom {
            minutes: wanted,
            no_room: false,
            left: None,
        };
    }
    let fill = status.get("fill").and_then(Value::as_bool) == Some(true);
    let kept = if fill {
        FINISH_MARGIN_MINUTES
    } else {
        FINISH_MARGIN_MINUTES
            .max(((number(status.get("totalMinutes")) as f64) * 0.2).round() as i64)
    };
    let room = if state == "passed" {
        0
    } else {
        number(status.get("leftMinutes")) - kept
    };
    let minutes = 0.max(wanted.min(room));
    JudgeRoom {
        minutes,
        no_room: minutes < wanted.min(MIN_JUDGE_MINUTES),
        left: Some(0.max(number(status.get("leftMinutes")))),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn model_of(target: Option<&Value>) -> Option<&str> {
    target
        .and_then(|target| target.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
}

fn loop_json(info: &super::LoopInfo) -> Value {
    json!({
        "name": info.name.clone(),
        "ask": info.ask.to_string_lossy(),
        "findings": info.findings.to_string_lossy(),
        "answers": info.answers.to_string_lossy(),
    })
}

fn fallback_json(fallback_target: &Value, same_as_builder: bool) -> Map<String, Value> {
    let mut map = Map::new();
    if fallback_target.is_null() {
        return map;
    }
    map.insert("fallbackTarget".to_owned(), fallback_target.clone());
    if same_as_builder {
        map.insert("fallbackSameAsBuilder".to_owned(), Value::Bool(true));
    }
    map
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfReview {
    Absent,
    Yes,
    Null,
}

fn put_self_review(map: &mut Map<String, Value>, self_review: SelfReview) {
    match self_review {
        SelfReview::Absent => {}
        SelfReview::Yes => {
            map.insert("selfReview".to_owned(), Value::Bool(true));
        }
        SelfReview::Null => {
            map.insert("selfReview".to_owned(), Value::Null);
        }
    }
}

fn solo_call(
    root: &Path,
    config: &Value,
    loop_name: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Value, Fail> {
    let mut base = Map::new();
    base.insert("enabled".to_owned(), Value::Bool(true));
    base.insert("solo".to_owned(), Value::Bool(true));
    base.insert("via".to_owned(), Value::String("self".to_owned()));
    base.insert("configured".to_owned(), Value::Bool(true));
    base.insert("selfReview".to_owned(), Value::Bool(true));
    if let Some(name) = loop_name {
        let info = super::check_loop_name(root, name)?;
        base.insert(
            "brief".to_owned(),
            Value::String(info.ask.display().to_string()),
        );
        base.insert(
            "findings".to_owned(),
            Value::String(info.findings.display().to_string()),
        );
        base.insert("deadlineMinutes".to_owned(), json!(LOOP_MINUTES));
        base.insert("loop".to_owned(), loop_json(&info));
        let steps = crate::solo::loop_steps(&crate::solo::LoopSteps {
            name,
            ask: &info.ask.display().to_string(),
            findings: &info.findings.display().to_string(),
            answers: &info.answers.display().to_string(),
            minutes: LOOP_MINUTES as u64,
        });
        base.insert("steps".to_owned(), json!(steps));
        return Ok(Value::Object(base));
    }
    let total = rounds::planned_rounds(root, config.get("review").unwrap_or(&Value::Null));
    let status = rounds::round_status(root, total);
    let room = judge_room(root, config, now);
    base.insert(
        "brief".to_owned(),
        Value::String(rounds::brief_file(root).display().to_string()),
    );
    base.insert(
        "findings".to_owned(),
        Value::String(rounds::findings_file(root).display().to_string()),
    );
    base.insert("deadlineMinutes".to_owned(), json!(room.minutes));
    if room.no_room {
        base.insert("noRoom".to_owned(), Value::Bool(true));
        base.insert("minutesLeft".to_owned(), json!(room.left.unwrap_or(0)));
    }
    base.insert(
        "round".to_owned(),
        json!({
            "slot": status.slot,
            "total": total,
            "lens": status.lens,
            "held": status.entries.len(),
            "open": status.in_progress,
            "done": status.done,
        }),
    );
    Ok(Value::Object(base))
}

/// How to start the judge. `via` is command, harness or none; a solo run starts no judge.
pub fn review_call(
    root: &Path,
    config: &Value,
    loop_name: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Value, Fail> {
    let loop_name = loop_name.filter(|name| !name.is_empty());
    if crate::solo::is_solo(root) {
        return solo_call(root, config, loop_name, now);
    }
    let review = config.get("review").cloned().unwrap_or(Value::Null);
    if review.get("enabled").and_then(Value::as_bool) == Some(false) {
        return Ok(json!({ "enabled": false }));
    }
    let fallback_target = config::helper_target(config, "fallback", "fallback judge")?;
    let fallback_target = fallback_target.unwrap_or(Value::Null);
    let target = config::helper_target(config, "review", "judge")?;
    let command = text(&review, "command").unwrap_or("");
    let provider = review.get("provider");
    let only = config
        .get("helper")
        .and_then(|helper| helper.get("only"))
        .and_then(Value::as_str);
    delegate::check_command(command, provider, "judge", only)?;

    let builder = config
        .get("builder")
        .and_then(|builder| builder.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let fallback_model = model_of(Some(&fallback_target)).unwrap_or("");
    let same_as_builder = models::same_model(fallback_model, builder);
    let fallback = fallback_json(&fallback_target, same_as_builder);
    let review_model = text(&review, "model").unwrap_or("");
    let judge_model = target
        .as_ref()
        .and_then(|target| target.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .unwrap_or(review_model);
    let mut self_review = if models::same_model(judge_model, builder) {
        SelfReview::Yes
    } else {
        SelfReview::Absent
    };
    // Distill picks the judge when config names none, so the call is a harness call with an empty model.
    let no_target = target
        .as_ref()
        .is_none_or(|target| target.is_null() || target.as_object().is_some_and(Map::is_empty));
    let distill_pick =
        command.trim().is_empty() && no_target && only.is_none_or(|only| only.is_empty());
    if distill_pick {
        self_review = SelfReview::Null;
    }

    if let Some(name) = loop_name {
        let info = super::check_loop_name(root, name)?;
        let mut base = Map::new();
        base.insert("enabled".to_owned(), Value::Bool(true));
        base.insert(
            "brief".to_owned(),
            Value::String(info.ask.display().to_string()),
        );
        base.insert(
            "findings".to_owned(),
            Value::String(info.findings.display().to_string()),
        );
        base.insert("deadlineMinutes".to_owned(), json!(LOOP_MINUTES));
        base.insert("loop".to_owned(), loop_json(&info));
        put_self_review(&mut base, self_review);
        if !command.is_empty() {
            base.insert("via".to_owned(), Value::String("command".to_owned()));
            base.insert("configured".to_owned(), Value::Bool(true));
            base.insert(
                "model".to_owned(),
                model_of(target.as_ref())
                    .map(|model| Value::String(model.to_owned()))
                    .unwrap_or_else(|| match text(&review, "model") {
                        Some(model) => Value::String(model.to_owned()),
                        None => Value::Null,
                    }),
            );
            base.extend(fallback);
            return Ok(Value::Object(base));
        }
        let target = if distill_pick {
            json!({ "model": "" })
        } else {
            target.clone().unwrap_or_else(|| json!({}))
        };
        let task = super::loop_task(root, name);
        base.insert("via".to_owned(), Value::String("harness".to_owned()));
        base.insert("configured".to_owned(), Value::Bool(true));
        base.insert(
            "delegateTask".to_owned(),
            json!({
                "title": format!("100x loop judge. {name}"),
                "role": "review",
                "isolation": "shared",
                "mode": "async",
                "target": target,
                "task": task,
            }),
        );
        base.insert(
            "startInCursor".to_owned(),
            Value::String(delegate::cursor_route(Some(&target))),
        );
        base.extend(fallback);
        return Ok(Value::Object(base));
    }

    let total = rounds::planned_rounds(root, &review);
    let status = rounds::round_status(root, total);
    let room = judge_room(root, config, now);
    let mut base = Map::new();
    base.insert("enabled".to_owned(), Value::Bool(true));
    base.insert(
        "brief".to_owned(),
        Value::String(rounds::brief_file(root).display().to_string()),
    );
    base.insert(
        "findings".to_owned(),
        Value::String(rounds::findings_file(root).display().to_string()),
    );
    base.insert("deadlineMinutes".to_owned(), json!(room.minutes));
    put_self_review(&mut base, self_review);
    if room.no_room {
        base.insert("noRoom".to_owned(), Value::Bool(true));
        base.insert("minutesLeft".to_owned(), json!(room.left.unwrap_or(0)));
    }
    base.insert(
        "round".to_owned(),
        json!({
            "slot": status.slot,
            "total": total,
            "lens": status.lens,
            "held": status.entries.len(),
            "open": status.in_progress,
            "done": status.done,
        }),
    );
    if !command.is_empty() {
        base.insert("via".to_owned(), Value::String("command".to_owned()));
        base.insert("configured".to_owned(), Value::Bool(true));
        base.insert(
            "model".to_owned(),
            model_of(target.as_ref())
                .map(|model| Value::String(model.to_owned()))
                .unwrap_or_else(|| match text(&review, "model") {
                    Some(model) => Value::String(model.to_owned()),
                    None => Value::Null,
                }),
        );
        base.extend(fallback);
        return Ok(Value::Object(base));
    }
    let target = if distill_pick {
        json!({ "model": "" })
    } else {
        target.clone().unwrap_or_else(|| json!({}))
    };
    let slot = status.slot.unwrap_or(total);
    let lens = status.lens.unwrap_or("ship");
    let task = super::review_task(root, super::TaskPlan { slot, total, lens });
    let title = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    base.insert("via".to_owned(), Value::String("harness".to_owned()));
    base.insert("configured".to_owned(), Value::Bool(true));
    base.insert(
        "delegateTask".to_owned(),
        json!({
            "title": format!("100x review. {title}"),
            "role": "review",
            "isolation": "shared",
            "mode": "async",
            "target": target,
            "task": task,
        }),
    );
    base.insert(
        "startInCursor".to_owned(),
        Value::String(delegate::cursor_route(Some(&target))),
    );
    base.extend(fallback);
    Ok(Value::Object(base))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn loop_json_keeps_a_path_that_is_not_utf8() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::path::PathBuf;

        let path = PathBuf::from(OsString::from_vec(vec![b'/', 0xff, b'l']));
        let info = super::super::LoopInfo {
            name: "pass-1".to_owned(),
            ask: path.clone(),
            findings: path.clone(),
            answers: path.clone(),
        };
        let value = loop_json(&info);
        assert_eq!(value["ask"].as_str(), Some(path.to_string_lossy().as_ref()));
    }

    #[test]
    fn a_checkable_reason_is_ascii_the_way_javascript_reads_it() {
        assert!(!points_at_something(
            "кнопка скрыта намеренно и/или не нужна"
        ));
        assert!(!points_at_something("seen on page ３ of the menu"));
        assert!(points_at_something("fixed in abc1234"));
        assert!(points_at_something("see src/app.rs"));
        assert!(points_at_something("takes 3 clicks"));
    }

    #[test]
    fn a_finding_id_ends_at_a_non_ascii_letter() {
        let parsed = parse_findings("## F1é broken layout\n");
        assert_eq!(
            parsed
                .findings
                .iter()
                .map(|f| (f.id.as_str(), f.title.as_str()))
                .collect::<Vec<_>>(),
            vec![("F1", "é broken layout")]
        );
    }

    #[test]
    fn findings_parse_from_headings_and_bullets() {
        let parsed = parse_findings(
            "## F1 [blocker] Nav overflows\ntext\n### F2: major - Dim text\n- F3 (minor) Odd spacing\n## F4 No severity here\n## F5 [minor] Blocker rules are unclear\n## F6 Minor typo in the footer\n## F1 [nit] repeated\n",
        );
        let rows: Vec<(&str, &str, &str)> = parsed
            .findings
            .iter()
            .map(|f| (f.id.as_str(), f.severity.as_str(), f.title.as_str()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("F1", "blocker", "Nav overflows"),
                ("F2", "major", "Dim text"),
                ("F3", "minor", "Odd spacing"),
                ("F4", "blocker", "No severity here"),
                ("F5", "minor", "Blocker rules are unclear"),
                ("F6", "blocker", "Minor typo in the footer"),
            ]
        );
        assert_eq!(parsed.warnings.len(), 3);
        let warnings = parsed.warnings.join(" ");
        assert!(warnings.contains("F4 has no severity word, so it counts as a blocker"));
        assert!(warnings.contains("F6 has no severity word"));
        assert!(warnings.contains("F1 appears more than once"));
    }

    #[test]
    fn a_crlf_findings_or_triage_file_parses_nothing_as_upstream_does() {
        let parsed = parse_findings("## F1 [major] Title\r\nWhere: the menu\r\n");
        assert!(parsed.findings.is_empty());
        let triage = parse_triage("F1 accept. fixed in abc1234\r\n");
        assert!(triage.entries.is_empty());
    }

    #[test]
    fn reviewer_sections_are_not_findings() {
        let parsed = parse_findings(
            "## F1 [major] Real finding\nEvidence: ran it\n\n## Earlier findings check\n- F1 fixed, saw it work\nF2: not fixed, still overflows\n### F3 regressed\n\n## What is good\n- F4 keep the pages as they are\n\n## Verdict\nReady to ship: no\n",
        );
        assert_eq!(
            parsed
                .findings
                .iter()
                .map(|f| f.id.as_str())
                .collect::<Vec<_>>(),
            vec!["F1"]
        );
        let later = parse_findings(
            "## Earlier findings check\nRound 1 F1 - fixed\n\n## F2 [minor] New one\n",
        );
        assert_eq!(
            later
                .findings
                .iter()
                .map(|f| f.id.as_str())
                .collect::<Vec<_>>(),
            vec!["F2"]
        );
    }

    #[test]
    fn triage_lines_accept_the_ways_a_model_writes_them() {
        let parsed = parse_triage(
            "F1 accept. fixed in abc\n- F2: rejected - the button is hidden on purpose\n**F3** deferred. needs a backend\nF4 DEFER later\nSome prose that mentions F9 but is not a decision\n",
        );
        let rows: Vec<(&str, &str, &str)> = parsed
            .entries
            .iter()
            .map(|(id, entry)| (id.as_str(), entry.decision.as_str(), entry.reason.as_str()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("F1", "accept", "fixed in abc"),
                ("F2", "reject", "the button is hidden on purpose"),
                ("F3", "defer", "needs a backend"),
                ("F4", "defer", "later"),
            ]
        );
        assert!(parsed.errors.is_empty());
    }

    #[test]
    fn a_lowercase_line_counts_and_a_repeat_is_an_error() {
        let parsed = parse_triage(
            "f2 rejected: the footer is the brand name, see README.md\n- F2 accept. fixed in abc1234\n",
        );
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].1.decision, "accept");
        assert_eq!(parsed.errors, vec!["F2 is triaged twice in triage.md"]);
    }

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let boxed = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(boxed.path().join(".100x/review")).expect("state");
        for (name, text) in files {
            fs::write(boxed.path().join(".100x/review").join(name), text).expect("file");
        }
        boxed
    }

    #[test]
    fn triage_passes_when_every_finding_has_a_decision_and_a_reason() {
        let boxed = project(&[
            ("findings.md", "## F1 [major] One\n\n## F2 [minor] Two\n"),
            (
                "triage.md",
                "F1 accept. fixed in a1b2c3d, the row wraps\nF2 reject. intentional, the hint is decorative and the label passes AA at 4.6:1\n",
            ),
        ]);
        let check = check_triage(boxed.path());
        assert!(check.errors.is_empty(), "{:?}", check.errors);
        let summary = check.summary.expect("summary");
        assert_eq!(
            (
                summary.flags,
                summary.accepted,
                summary.rejected,
                summary.untriaged
            ),
            (2, 1, 1, 0)
        );
    }

    #[test]
    fn triage_json_keeps_the_detail_order_the_reviewer_wrote() {
        let boxed = project(&[
            (
                "findings.md",
                "## F1 [major] One\nEvidence: saw it\nWhere: the menu\n",
            ),
            ("triage.md", "F1 accept. fixed in a1b2c3d\n"),
        ]);
        let check = check_triage(boxed.path());
        let row = serde_json::to_string(&check.rows[0]).expect("row");
        let evidence = row.find("\"evidence\"").expect("evidence");
        let at = row.find("\"where\"").expect("where");
        assert!(evidence < at, "{row}");
    }

    #[test]
    fn triage_refuses_what_is_missing_or_weak() {
        let cases = [
            (
                "F1 accept. done\n",
                "## F1 [major] One\n## F2 [minor] Two\n",
                "no triage for F2",
            ),
            (
                "F1 accept.\nF2 reject. fine\n",
                "## F1 [major] One\n## F2 [minor] Two\n",
                "F1 accept needs a reason of at least 15 characters",
            ),
            (
                "F1 defer. needs a backend that is not built\n",
                "## F1 [blocker] Broken\n",
                "F1 is a blocker and cannot be deferred",
            ),
            (
                "F1 defer. needs a backend that is not built\n",
                "## F1 critical thing that blocks the owner\n",
                "F1 is a blocker and cannot be deferred",
            ),
            (
                "F1 accept. blah blah blah blah blah\nF2 reject. fine\n",
                "## F1 [major] One\n## F2 [minor] Two\n",
                "F1 accept needs a reason that points at something checkable",
            ),
            (
                "F1 accept. fixed in a1b2c3d\nF2 reject. it is fine and not a real issue at all\n",
                "## F1 [major] One\n## F2 [minor] Two\n",
                "F2 reject needs a reason that points at something checkable",
            ),
            (
                "F1 accept. a\nF2 reject. b\nF7 accept. c\n",
                "## F1 [major] One\n## F2 [minor] Two\n",
                "mentions F7, which is not in findings.md",
            ),
            (
                "F1 accept. a\nF1 reject. b\nF2 reject. c\n",
                "## F1 [major] One\n## F2 [minor] Two\n",
                "F1 is triaged twice",
            ),
        ];
        for (triage, findings, wanted) in cases {
            let boxed = project(&[("findings.md", findings), ("triage.md", triage)]);
            let check = check_triage(boxed.path());
            assert!(
                check.errors.iter().any(|error| error.contains(wanted)),
                "wanted {wanted:?}, got {:?}",
                check.errors
            );
        }
        let boxed = project(&[]);
        assert!(check_triage(boxed.path()).errors[0].contains("no findings file"));
        let boxed = project(&[("findings.md", "# Findings\n\nI looked around.\n")]);
        assert!(
            check_triage(boxed.path())
                .errors
                .iter()
                .any(|error| error.contains("no findings") && error.contains("No findings"))
        );
    }

    #[test]
    fn a_review_that_found_nothing_passes_when_it_says_so() {
        let boxed = project(&[(
            "findings.md",
            "# Findings\n\nNo findings. I ran the matrix and used it for ten minutes.\n",
        )]);
        let check = check_triage(boxed.path());
        assert!(check.errors.is_empty(), "{:?}", check.errors);
        assert_eq!(check.summary.expect("summary").flags, 0);
    }

    #[test]
    fn judge_room_keeps_the_configured_wait_without_a_clock() {
        let boxed = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(boxed.path().join(".100x")).expect("state");
        let config = json!({ "review": { "timeoutMinutes": 90 } });
        let room = judge_room(boxed.path(), &config, Utc::now());
        assert_eq!(room.minutes, 90);
        assert!(!room.no_room);
        assert_eq!(room.left, None);
    }

    #[test]
    fn a_review_call_with_no_model_is_distills_harness_case() {
        let boxed = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(boxed.path().join(".100x")).expect("state");
        fs::write(boxed.path().join(".100x/project.md"), "# Demo\n").expect("project");
        let config = json!({
            "review": { "enabled": true, "timeoutMinutes": 90, "rounds": 1 },
            "builder": { "model": null },
            "helper": { "only": null },
            "subagents": { "models": {} },
        });
        let call = review_call(boxed.path(), &config, None, Utc::now()).expect("call");
        assert_eq!(call["via"], "harness");
        assert_eq!(call["delegateTask"]["target"]["model"], "");
        assert_eq!(call["selfReview"], Value::Null);
        let route = call["startInCursor"].as_str().expect("route");
        assert!(route.contains("prompt"));
        assert!(route.contains("wakes this thread"));
        assert!(!route.contains("model:"));
    }

    #[test]
    fn an_empty_loop_name_is_no_loop() {
        let boxed = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(boxed.path().join(".100x")).expect("state");
        fs::write(boxed.path().join(".100x/project.md"), "# Demo\n").expect("project");
        let config = json!({
            "review": { "enabled": true, "timeoutMinutes": 90, "rounds": 1 },
            "builder": { "model": null },
            "helper": { "only": null },
            "subagents": { "models": {} },
        });
        let call = review_call(boxed.path(), &config, Some(""), Utc::now()).expect("call");
        assert!(call.get("loop").is_none());
        assert_eq!(call["via"], "harness");
    }

    #[test]
    fn a_finding_bracket_holds_a_severity_in_any_case_and_a_checkable_reason_is_case_insensitive() {
        let parsed = parse_findings("## F1 [Major] Title\n");
        assert_eq!(parsed.findings[0].severity, "major");
        assert!(
            reason_problem("reject", "documented on purpose in README.MD").is_none(),
            "{}",
            reason_problem("reject", "documented on purpose in README.MD").unwrap_or_default()
        );
    }

    #[test]
    fn a_reason_length_is_measured_in_utf16_units_as_upstream_does() {
        // 14 chars but 15 UTF-16 units, so upstream accepts this accept reason.
        assert!(reason_problem("accept", "a1b2c3d fixed😀").is_none());
    }

    #[test]
    fn a_byte_that_is_not_utf8_does_not_hide_the_findings_file() {
        let boxed = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(rounds::review_dir(boxed.path())).expect("review");
        fs::write(
            rounds::findings_file(boxed.path()),
            b"# Findings\nNo findings.\n\xff\n",
        )
        .expect("findings");
        let check = check_triage(boxed.path());
        assert!(check.errors.is_empty(), "{:?}", check.errors);
    }

    #[test]
    fn a_command_without_a_model_stays_a_command() {
        let boxed = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(boxed.path().join(".100x")).expect("state");
        let config = json!({
            "review": { "enabled": true, "timeoutMinutes": 90, "rounds": 1, "command": "judge --context 300k" },
            "builder": { "model": null },
            "helper": { "only": null },
        });
        let call = review_call(boxed.path(), &config, None, Utc::now()).expect("call");
        assert_eq!(call["via"], "command");
        assert!(call.get("selfReview").is_none());
        assert_eq!(call["model"], Value::Null);
    }
}
