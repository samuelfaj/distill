// Modified for Distill by Samuel Fajreldines, 2026.
//! The deadline, `.100x/clock.json` (upstream `lib/clock.mjs`, `100x clock`).

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{
    DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, TimeZone, Timelike, Utc,
};
use serde_json::{Map, Value, json};

use crate::{CmdResult, Ctx, Fail, paths, project};

pub const USAGE: &str = "
100x clock set <when> [--fill]   start the clock for this project. 17:30, 5pm, +90m, +2h or +1h30m
100x clock [--json]              minutes left, percent used and the deadline
100x clock stop \"<reason>\"       end a fill clock early, the report shows why
100x clock clear                 remove it

An agent has no sense of time, so a deadline is kept here and read back at every stage boundary. A time of day that has
passed today means tomorrow. The clock lives in .100x/clock.json of the project.
--fill means use all the time, for \"work for 10 hours\". finish refuses until the work time is over. The last tenth of
the time, at most an hour, is kept for the final review and finish. clock stop is the only way out before that.
";

/// The clock file of a project.
pub fn clock_file(root: &Path) -> PathBuf {
    project::state_file(root, &["clock.json"])
}

fn pad(value: u32) -> String {
    format!("{value:02}")
}

/// Local hours and minutes, `17:30`.
pub fn clock_time(date: DateTime<Utc>) -> String {
    let local = date.with_timezone(&Local);
    format!("{}:{}", pad(local.hour()), pad(local.minute()))
}

fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn iso_millis(date: DateTime<Utc>) -> String {
    date.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `Utc::now` carries sub-millisecond digits, but the record keeps milliseconds. Status math must use the same
/// moment that was written, or a half-minute span reads as a minute less than it is.
fn now_millis() -> DateTime<Utc> {
    DateTime::from_timestamp_millis(Utc::now().timestamp_millis())
        .expect("now is a valid timestamp")
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn too_far(text: &str) -> Fail {
    Fail::new(format!("\"{text}\" is too far away to be a deadline."))
}

/// A local datetime as UTC. An ambiguous time takes the first one, and a time in
/// a DST gap rolls forward an hour, as upstream's `setHours` does.
fn resolve_local<Tz: TimeZone>(zone: &Tz, naive: chrono::NaiveDateTime) -> Option<DateTime<Tz>> {
    match zone.from_local_datetime(&naive) {
        chrono::LocalResult::Single(time) => Some(time),
        chrono::LocalResult::Ambiguous(first, _) => Some(first),
        chrono::LocalResult::None => zone
            .from_local_datetime(&(naive + chrono::Duration::hours(1)))
            .earliest(),
    }
}

fn local_at(date: chrono::NaiveDate, hours: u32, minutes: u32) -> Option<DateTime<Utc>> {
    let naive = date.and_hms_opt(hours, minutes, 0)?;
    resolve_local(&Local, naive).map(|time| time.with_timezone(&Utc))
}

/// A deadline from words an owner would type. 17:30, 5pm, 5:30pm, +90m, +2h, +1h30m, for 10 hours, until 6am, by 5pm, or an ISO date and time.
/// The ISO forms `Date.parse` reads: a date and a time with seconds and a
/// fraction optional, and `Z`, `+HH:MM` or `+HHMM` optional.
fn parse_iso(raw: &str) -> Option<DateTime<Utc>> {
    let iso = regex::Regex::new(
        r"^([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[Tt ]([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?([Zz]|[+-][0-9]{2}:?[0-9]{2})?)?$",
    )
    .expect("valid iso");
    let hit = iso.captures(raw)?;
    let number = |index: usize| {
        hit.get(index)
            .and_then(|part| part.as_str().parse::<u32>().ok())
    };
    let date = NaiveDate::from_ymd_opt(number(1)? as i32, number(2)?, number(3)?)?;
    let hours = number(4)?;
    let minutes = number(5)?;
    let seconds = number(6).unwrap_or(0);
    let digits = hit.get(7).map_or("", |part| part.as_str());
    let taken = digits.len().min(9);
    let mut nanos = 0_u32;
    for byte in digits.bytes().take(taken) {
        nanos = nanos * 10 + u32::from(byte - b'0');
    }
    nanos *= 10_u32.pow((9 - taken) as u32);
    let naive = NaiveDateTime::new(
        date,
        NaiveTime::from_hms_nano_opt(hours, minutes, seconds, nanos)?,
    );
    match hit.get(8).map(|zone| zone.as_str()) {
        None => resolve_local(&Local, naive).map(|at| at.with_timezone(&Utc)),
        Some("Z" | "z") => Some(Utc.from_utc_datetime(&naive)),
        Some(offset) => {
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let body = &offset[1..];
            let (hours, minutes) = body.split_once(':').unwrap_or_else(|| body.split_at(2));
            let zone = chrono::FixedOffset::east_opt(
                sign * (hours.parse::<i32>().ok()? * 3600 + minutes.parse::<i32>().ok()? * 60),
            )?;
            zone.from_local_datetime(&naive)
                .single()
                .map(|at| at.with_timezone(&Utc))
        }
    }
}

pub fn parse_deadline(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, Fail> {
    let lowered = text.trim().to_lowercase();
    let mut input = lowered.as_str();
    for word in ["in", "for", "until", "by"] {
        if let Some(rest) = input.strip_prefix(word)
            && let Some(rest) = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t'))
        {
            input = rest.trim_start();
            break;
        }
    }

    const UNITS: &[(&str, f64)] = &[
        ("m", 1.0),
        ("min", 1.0),
        ("mins", 1.0),
        ("minute", 1.0),
        ("minutes", 1.0),
        ("h", 60.0),
        ("hr", 60.0),
        ("hrs", 60.0),
        ("hour", 60.0),
        ("hours", 60.0),
        ("d", 1440.0),
        ("day", 1440.0),
        ("days", 1440.0),
        ("w", 10080.0),
        ("week", 10080.0),
        ("weeks", 10080.0),
    ];

    let span_text = input.strip_prefix('+').unwrap_or(input).trim();
    let span_whole =
        regex::Regex::new(r"^([0-9]+(?:\.[0-9]+)?\s*[a-z]+\s*)+$").expect("valid span");
    if span_whole.is_match(span_text) {
        let part = regex::Regex::new(r"([0-9]+(?:\.[0-9]+)?)\s*([a-z]+)").expect("valid span part");
        let mut minutes = 0.0_f64;
        let mut known = true;
        for hit in part.captures_iter(span_text) {
            let count: f64 = hit
                .get(1)
                .and_then(|number| number.as_str().parse().ok())
                .unwrap_or(0.0);
            let unit = hit.get(2).map_or("", |unit| unit.as_str());
            match UNITS.iter().find(|(name, _)| *name == unit) {
                Some((_, per)) => minutes += count * per,
                None => {
                    known = false;
                    break;
                }
            }
        }
        if known && minutes > 0.0 {
            let at = now.timestamp_millis() as f64 + minutes * 60_000.0;
            if !at.is_finite() || at.abs() > 8.64e15 {
                return Err(too_far(text));
            }
            return DateTime::from_timestamp_millis(at as i64).ok_or_else(|| too_far(text));
        }
    }

    let clock =
        regex::Regex::new(r"^([0-9]{1,2})(?::([0-9]{2}))?\s*(am|pm)?$").expect("valid clock");
    if let Some(hit) = clock.captures(input)
        && (hit.get(2).is_some() || hit.get(3).is_some())
    {
        let mut hours: i64 = hit
            .get(1)
            .and_then(|number| number.as_str().parse().ok())
            .unwrap_or(0);
        let minutes: i64 = hit
            .get(2)
            .and_then(|number| number.as_str().parse().ok())
            .unwrap_or(0);
        match hit.get(3).map(|part| part.as_str()) {
            Some("pm") if hours < 12 => hours += 12,
            Some("am") if hours == 12 => hours = 0,
            _ => {}
        }
        if hours > 23 || minutes > 59 {
            return Err(Fail::new(format!("\"{text}\" is not a time of day.")));
        }
        let local_now = now.with_timezone(&Local);
        let mut date = local_now.date_naive();
        let mut at = local_at(date, hours as u32, minutes as u32)
            .ok_or_else(|| Fail::new(format!("\"{text}\" is not a time of day.")))?;
        if at <= now {
            date = date.succ_opt().unwrap_or(date);
            at = local_at(date, hours as u32, minutes as u32)
                .ok_or_else(|| Fail::new(format!("\"{text}\" is not a time of day.")))?;
        }
        return Ok(at);
    }

    if input.chars().count() > 10 {
        let raw = text.trim();
        if let Ok(at) = DateTime::parse_from_rfc3339(raw) {
            return DateTime::from_timestamp_millis(at.timestamp_millis())
                .ok_or_else(|| too_far(text));
        }
        if let Some(at) = parse_iso(raw) {
            return Ok(at);
        }
    }
    Err(Fail::new(format!(
        "Could not read \"{text}\" as a deadline. Try 17:30, 5pm, +90m, for 10 hours, 2 days or +1h30m."
    )))
}

/// A fill clock means "use the whole time". finish refuses until the work time is over. The last tenth of the time,
/// at most an hour, is kept for the final review, the matrix and finish itself.
pub fn reserve_minutes_for(total_minutes: f64) -> f64 {
    (total_minutes * 0.1).round().clamp(1.0, 60.0)
}

enum ReadRecord {
    Missing,
    Unreadable(String),
    Record(Map<String, Value>),
}

fn damaged(root: &Path, why: &str) -> String {
    let relative = paths::relative(root, &clock_file(root));
    let file = if relative.is_empty() {
        "clock.json".to_owned()
    } else {
        relative
    };
    format!(
        "The clock file {file} cannot be read ({why}). It holds the deadline. Set the clock again with `100x clock set <time>`, add --fill for a fill clock, or delete it on purpose with `100x clock clear`."
    )
}

fn read_record(root: &Path) -> ReadRecord {
    let file = clock_file(root);
    let bytes = match fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ReadRecord::Missing,
        Err(error) => {
            return ReadRecord::Unreadable(damaged(root, &crate::seal::error_code(&error)));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return ReadRecord::Unreadable(damaged(root, "it is not valid JSON"));
    };
    let Value::Object(record) = parsed else {
        return ReadRecord::Unreadable(damaged(root, "it has no start or deadline"));
    };
    let date = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|date| date.with_timezone(&Utc))
    };
    if date("setAt").is_none() || date("deadline").is_none() {
        return ReadRecord::Unreadable(damaged(root, "it has no start or deadline"));
    }
    ReadRecord::Record(record)
}

fn date_of(record: &Map<String, Value>, key: &str) -> DateTime<Utc> {
    record
        .get(key)
        .and_then(Value::as_str)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|date| date.with_timezone(&Utc))
        .expect("a record was checked")
}

/// Sets the clock and returns its status.
pub fn set_clock(root: &Path, text: &str, now: DateTime<Utc>, fill: bool) -> Result<Value, Fail> {
    let deadline = parse_deadline(text, now)?;
    if deadline.timestamp_millis() - now.timestamp_millis() < 60_000 {
        return Err(Fail::new("The deadline is less than a minute away."));
    }
    let mut record = Map::new();
    record.insert("setAt".to_owned(), Value::String(iso_millis(now)));
    record.insert("deadline".to_owned(), Value::String(iso_millis(deadline)));
    if fill {
        record.insert("fill".to_owned(), Value::Bool(true));
    }
    crate::jsonfile::write(&clock_file(root), &Value::Object(record))?;
    Ok(clock_status(root, now))
}

/// The owner's way out of a fill clock when nothing more can be done. The report shows it.
pub fn stop_clock(root: &Path, reason: &str, now: DateTime<Utc>) -> Result<Value, Fail> {
    let mut record = match read_record(root) {
        ReadRecord::Unreadable(problem) => return Err(Fail::new(problem)),
        ReadRecord::Record(record) => record,
        ReadRecord::Missing => {
            return Err(Fail::new(
                "No fill clock is running, so there is nothing to stop. Set one with `100x clock set <time> --fill`.",
            ));
        }
    };
    if !record.get("fill").is_some_and(is_truthy) {
        return Err(Fail::new(
            "No fill clock is running, so there is nothing to stop. Set one with `100x clock set <time> --fill`.",
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(Fail::new(
            "Say why: `100x clock stop \"<reason>\"`. The report shows it.",
        ));
    }
    record.insert(
        "stopped".to_owned(),
        json!({ "at": iso_millis(now), "reason": reason }),
    );
    crate::jsonfile::write(&clock_file(root), &Value::Object(record))?;
    Ok(clock_status(root, now))
}

/// Removes the clock, and says whether there was one.
pub fn clear_clock(root: &Path) -> Result<bool, Fail> {
    let file = clock_file(root);
    let had = file.exists();
    match fs::remove_file(&file) {
        Ok(()) => Ok(had),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(had),
        Err(error) => Err(Fail::new(format!(
            "The clock file {} cannot be removed ({error}).",
            file.display()
        ))),
    }
}

/// When the clock was set and how long it was set for, or `None` when there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSpan {
    pub set_at: DateTime<Utc>,
    pub minutes: i64,
}

pub fn clock_span(root: &Path) -> Option<ClockSpan> {
    let ReadRecord::Record(record) = read_record(root) else {
        return None;
    };
    let set_at = date_of(&record, "setAt");
    let deadline = date_of(&record, "deadline");
    let minutes = js_round((deadline - set_at).num_milliseconds() as f64 / 60_000.0);
    Some(ClockSpan {
        set_at,
        minutes: minutes as i64,
    })
}

pub fn clock_status(root: &Path, now: DateTime<Utc>) -> Value {
    let record = match read_record(root) {
        ReadRecord::Missing => return json!({ "state": "none" }),
        ReadRecord::Unreadable(problem) => {
            return json!({ "state": "unreadable", "problem": problem });
        }
        ReadRecord::Record(record) => record,
    };
    let deadline = date_of(&record, "deadline");
    let set_at = date_of(&record, "setAt");
    let total = (deadline - set_at).num_milliseconds().max(1);
    let left = (deadline - now).num_milliseconds();
    let mut status = Map::new();
    status.insert(
        "state".to_owned(),
        Value::String(if left > 0 { "running" } else { "passed" }.to_owned()),
    );
    status.insert(
        "deadline".to_owned(),
        Value::String(
            record
                .get("deadline")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        ),
    );
    status.insert(
        "deadlineLocal".to_owned(),
        Value::String(clock_time(deadline)),
    );
    status.insert(
        "leftMinutes".to_owned(),
        json!(js_round(left as f64 / 60_000.0) as i64),
    );
    status.insert(
        "totalMinutes".to_owned(),
        json!(js_round(total as f64 / 60_000.0) as i64),
    );
    status.insert(
        "usedPercent".to_owned(),
        json!(js_round(((total - left) as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as i64),
    );
    if !record.get("fill").is_some_and(is_truthy) {
        return Value::Object(status);
    }
    let reserve = reserve_minutes_for(js_round(total as f64 / 60_000.0)) as i64;
    let work_until = deadline - chrono::Duration::minutes(reserve);
    let work_left = ((work_until - now).num_milliseconds() as f64 / 60_000.0).ceil() as i64;
    status.insert("fill".to_owned(), Value::Bool(true));
    status.insert("reserveMinutes".to_owned(), json!(reserve));
    status.insert(
        "workUntil".to_owned(),
        Value::String(iso_millis(work_until)),
    );
    status.insert(
        "workUntilLocal".to_owned(),
        Value::String(clock_time(work_until)),
    );
    status.insert("workLeftMinutes".to_owned(), json!(work_left.max(0)));
    status.insert(
        "stopped".to_owned(),
        record.get("stopped").cloned().unwrap_or(Value::Null),
    );
    status.insert(
        "setAt".to_owned(),
        Value::String(
            record
                .get("setAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        ),
    );
    Value::Object(status)
}

/// Whether finish may close the run: a plain deadline never blocks it, a fill clock blocks it until the work time is over.
#[derive(Debug, Clone)]
pub struct FillGate {
    pub ok: bool,
    pub status: Value,
    pub message: Option<String>,
}

pub fn fill_gate(root: &Path, now: DateTime<Utc>) -> FillGate {
    let status = clock_status(root, now);
    if status.get("state").and_then(Value::as_str) == Some("unreadable") {
        return FillGate {
            ok: false,
            message: status
                .get("problem")
                .and_then(Value::as_str)
                .map(str::to_owned),
            status,
        };
    }
    let fill = status.get("fill").is_some_and(is_truthy);
    let stopped = status.get("stopped").is_some_and(is_truthy);
    let work_left = status
        .get("workLeftMinutes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if !fill || stopped || work_left == 0 {
        return FillGate {
            ok: true,
            status,
            message: None,
        };
    }
    let span = if work_left >= 60 {
        format!("{} h {} min", work_left / 60, work_left % 60)
    } else {
        format!("{work_left} min")
    };
    let until = status
        .get("workUntilLocal")
        .and_then(Value::as_str)
        .unwrap_or("");
    FillGate {
        ok: false,
        message: Some(format!(
            "The clock says use all the time. {span} of work left, until {until}. Run the next round from references/fill.md of the 100x skill, then ask again. Only `100x clock stop \"<reason>\"` ends it earlier."
        )),
        status,
    }
}

/// The status as the one sentence the command prints.
pub fn describe(status: &Value) -> String {
    let text = |key: &str| status.get(key).and_then(Value::as_str).unwrap_or("");
    let number = |key: &str| status.get(key).and_then(Value::as_i64).unwrap_or(0);
    match text("state") {
        "none" => return "No clock is set. Set one with `100x clock set <time>`.".to_owned(),
        "unreadable" => return text("problem").to_owned(),
        "passed" => {
            return format!(
                "The deadline passed {} minutes ago, at {}.{}",
                -number("leftMinutes"),
                text("deadlineLocal"),
                if status.get("fill").is_some_and(is_truthy) {
                    " finish is allowed now."
                } else {
                    ""
                }
            );
        }
        _ => {}
    }
    let left_minutes = number("leftMinutes");
    let hours = left_minutes / 60;
    let left = if hours > 0 {
        format!("{hours} h {} min", left_minutes % 60)
    } else {
        format!("{left_minutes} min")
    };
    let base = format!(
        "{left} left of {} min, {}% used. Deadline {}.",
        number("totalMinutes"),
        number("usedPercent"),
        text("deadlineLocal")
    );
    if !status.get("fill").is_some_and(is_truthy) {
        return base;
    }
    if let Some(stopped) = status.get("stopped").filter(|value| is_truthy(value)) {
        return format!(
            "{base} Fill clock stopped early: {}",
            stopped.get("reason").and_then(Value::as_str).unwrap_or("")
        );
    }
    if number("workLeftMinutes") > 0 {
        format!(
            "{base} Use all of it. Work until {}, then {} min to finish. finish refuses before then.",
            text("workUntilLocal"),
            number("reserveMinutes")
        )
    } else {
        format!("{base} The work time is over. finish is allowed now.")
    }
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(argv, &[("json", false), ("fill", false)], true)?;
    let root = project::require_root(&ctx.cwd, &ctx.global)?;
    let now = now_millis();
    let (action, rest) = match parsed.positionals.split_first() {
        Some((action, rest)) => (action.as_str(), rest),
        None => ("status", &[][..]),
    };
    match action {
        "set" => {
            if rest.is_empty() {
                return Err(Fail::new(
                    "Usage: 100x clock set <when>. For example 17:30, 5pm, +90m or +2h.",
                ));
            }
            let status = set_clock(&root, &rest.join(" "), now, parsed.flag("fill"))?;
            if parsed.flag("json") {
                ctx.say(
                    serde_json::to_string_pretty(&status)
                        .map_err(|error| Fail::new(error.to_string()))?,
                );
            } else {
                ctx.say(format!("Clock set. {}", describe(&status)));
            }
            Ok(0)
        }
        "stop" => {
            let status = stop_clock(&root, &rest.join(" "), now)?;
            ctx.say(describe(&status));
            Ok(0)
        }
        "clear" => {
            ctx.say(if clear_clock(&root)? {
                "Clock cleared."
            } else {
                "No clock was set."
            });
            Ok(0)
        }
        "status" => {
            let status = clock_status(&root, now);
            if parsed.flag("json") {
                ctx.say(
                    serde_json::to_string_pretty(&status)
                        .map_err(|error| Fail::new(error.to_string()))?,
                );
            } else {
                ctx.say(describe(&status));
            }
            Ok(0)
        }
        other => Err(Fail::new(format!(
            "Unknown clock command \"{other}\". Use set, stop, clear or no argument."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn at(hours: u32, minutes: u32) -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(2026, 11, 16, hours, minutes, 0)
            .single()
            .expect("local time")
            .with_timezone(&Utc)
    }

    #[test]
    fn a_deadline_can_be_typed_the_way_a_person_says_it() {
        let now = at(13, 0);
        assert_eq!(parse_deadline("+90m", now).expect("span"), at(14, 30));
        assert_eq!(parse_deadline("+2h", now).expect("span"), at(15, 0));
        assert_eq!(parse_deadline("in 1h30m", now).expect("span"), at(14, 30));
        assert_eq!(parse_deadline("17:30", now).expect("clock"), at(17, 30));
        assert_eq!(
            parse_deadline("for 10 hours", now).expect("span"),
            now + chrono::Duration::hours(10)
        );
        assert_eq!(
            parse_deadline("For 2 days", now).expect("span"),
            now + chrono::Duration::hours(48)
        );
        assert_eq!(
            parse_deadline("until 6am", now).expect("clock"),
            Local
                .with_ymd_and_hms(2026, 11, 17, 6, 0, 0)
                .single()
                .expect("local")
                .with_timezone(&Utc)
        );
        assert_eq!(parse_deadline("by 5pm", now).expect("clock"), at(17, 0));
        assert_eq!(
            parse_deadline("in 60 minutes", now).expect("span"),
            at(14, 0)
        );
        assert_eq!(parse_deadline("5pm", now).expect("clock"), at(17, 0));
        assert_eq!(parse_deadline("5:30 PM", now).expect("clock"), at(17, 30));
        assert_eq!(
            parse_deadline("50 hours", now).expect("span"),
            now + chrono::Duration::hours(50)
        );
        assert_eq!(
            parse_deadline("2 days", now).expect("span"),
            now + chrono::Duration::days(2)
        );
        assert_eq!(
            parse_deadline("1 week", now).expect("span"),
            now + chrono::Duration::weeks(1)
        );
        assert_eq!(parse_deadline("90 minutes", now).expect("span"), at(14, 30));
        assert_eq!(
            parse_deadline("12am", now).expect("clock"),
            Local
                .with_ymd_and_hms(2026, 11, 17, 0, 0, 0)
                .single()
                .expect("local")
                .with_timezone(&Utc)
        );
        assert_eq!(
            parse_deadline("07:00", now).expect("clock"),
            Local
                .with_ymd_and_hms(2026, 11, 17, 7, 0, 0)
                .single()
                .expect("local")
                .with_timezone(&Utc)
        );
        assert_eq!(
            parse_deadline("2026-11-20T09:00:00Z", now)
                .expect("iso")
                .to_rfc3339(),
            "2026-11-20T09:00:00+00:00"
        );
        for bad in ["", "soon", "25:00", "7", "+x"] {
            let error = parse_deadline(bad, now).expect_err(bad);
            assert!(
                error.message.contains("Could not read")
                    || error.message.contains("not a time of day"),
                "{bad}: {}",
                error.message
            );
        }
    }

    #[test]
    fn a_span_too_long_to_be_a_date_is_refused_in_words() {
        let now = at(13, 0);
        for bad in ["2555555555555552m22m", "99999999999999999999 days"] {
            let error = parse_deadline(bad, now).expect_err(bad);
            assert!(
                error.message.contains("too far away to be a deadline"),
                "{bad}: {}",
                error.message
            );
        }
        assert!(parse_deadline("52 weeks", now).is_ok());
    }

    fn project(root: &Path) {
        std::fs::create_dir_all(root.join(".100x")).expect("project");
    }

    #[test]
    fn a_clock_that_cannot_be_removed_is_an_error() {
        use crate::cli::tests::run_in;
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        project(&root);
        std::fs::create_dir_all(clock_file(&root).join("busy")).expect("blocked clock");
        let global = temp.path().join("global");
        let (code, out, err) = run_in(&root, &global, &["clock", "clear"]);
        assert_ne!(code, 0, "{out}");
        assert!(!out.contains("Clock cleared"), "{out}");
        assert!(err.contains("cannot be removed"), "{err}");
    }

    #[test]
    fn one_minute_from_now_is_a_deadline() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        let now = at(13, 0) + chrono::Duration::microseconds(500);
        let status = set_clock(root, "+1m", now, false).expect("+1m is a minute away");
        assert_eq!(status["state"], json!("running"));
    }

    #[test]
    fn an_unreadable_clock_file_shows_the_node_error_code() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        std::fs::create_dir_all(clock_file(root)).expect("directory clock");
        let status = clock_status(root, at(9, 0));
        assert_eq!(status["state"], json!("unreadable"));
        assert!(
            describe(&status).contains("(EISDIR)"),
            "{}",
            describe(&status)
        );
    }

    #[test]
    fn a_half_minute_span_is_not_rounded_down_a_minute_by_sub_millisecond_now() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        let status = set_clock(root, "+2.5m", now_millis(), false).expect("+2.5m");
        assert_eq!(status["leftMinutes"], json!(3));
        assert_eq!(status["totalMinutes"], json!(3));
        assert!(
            describe(&status).contains("3 min left of 3 min"),
            "{}",
            describe(&status)
        );
    }

    #[test]
    fn the_clock_says_how_much_is_left_and_how_much_is_used() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        assert_eq!(clock_status(root, at(13, 0)), json!({ "state": "none" }));
        let start = at(13, 0);
        set_clock(root, "+120m", start, false).expect("set");
        let mid = clock_status(root, at(14, 0));
        assert_eq!(mid["state"], json!("running"));
        assert_eq!(mid["leftMinutes"], json!(60));
        assert_eq!(mid["totalMinutes"], json!(120));
        assert_eq!(mid["usedPercent"], json!(50));
        assert_eq!(mid["deadlineLocal"], json!("15:00"));
        assert!(
            describe(&mid).contains("1 h 0 min left of 120 min, 50% used. Deadline 15:00."),
            "{}",
            describe(&mid)
        );
        let late = clock_status(root, at(15, 20));
        assert_eq!(late["state"], json!("passed"));
        assert_eq!(late["leftMinutes"], json!(-20));
        assert_eq!(late["usedPercent"], json!(100));
        assert!(describe(&late).contains("passed 20 minutes ago"));
        assert!(clear_clock(root).expect("clear"));
        assert!(!clear_clock(root).expect("clear again"));
    }

    #[test]
    fn a_fill_clock_keeps_the_last_tenth_at_most_an_hour_for_finishing() {
        assert_eq!(reserve_minutes_for(600.0), 60.0);
        assert_eq!(reserve_minutes_for(300.0), 30.0);
        assert_eq!(reserve_minutes_for(2.0), 1.0);
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        set_clock(root, "+10h", at(8, 0), true).expect("set");
        let early = clock_status(root, at(9, 0));
        assert_eq!(early["fill"], json!(true));
        assert_eq!(early["reserveMinutes"], json!(60));
        assert_eq!(early["workUntilLocal"], json!("17:00"));
        assert_eq!(early["workLeftMinutes"], json!(480));
        assert!(
            describe(&early).contains(
                "Use all of it. Work until 17:00, then 60 min to finish. finish refuses before then."
            ),
            "{}",
            describe(&early)
        );
        let late = clock_status(root, at(17, 30));
        assert_eq!(late["workLeftMinutes"], json!(0));
        assert!(describe(&late).contains("The work time is over. finish is allowed now."));
    }

    #[test]
    fn the_gate_stays_shut_until_the_work_time_is_over() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        set_clock(root, "+3h", at(8, 0), false).expect("set");
        assert!(fill_gate(root, at(8, 10)).ok, "no fill, no gate");
        set_clock(root, "+10h", at(8, 0), true).expect("set");
        let shut = fill_gate(root, at(12, 0));
        assert!(!shut.ok);
        let message = shut.message.expect("message");
        assert!(
            message.contains("5 h 0 min of work left, until 17:00"),
            "{message}"
        );
        assert!(message.contains("references/fill.md"), "{message}");
        assert!(fill_gate(root, at(17, 1)).ok);
    }

    #[test]
    fn a_false_stopped_does_not_open_the_gate_or_read_as_stopped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        set_clock(root, "+10h", at(8, 0), true).expect("set");
        let text = std::fs::read_to_string(clock_file(root)).expect("clock");
        let mut record: Value = serde_json::from_str(&text).expect("record");
        record["stopped"] = json!(false);
        std::fs::write(clock_file(root), record.to_string()).expect("write");
        assert!(!fill_gate(root, at(12, 0)).ok);
        assert!(
            !describe(&clock_status(root, at(12, 0))).contains("stopped early"),
            "{}",
            describe(&clock_status(root, at(12, 0)))
        );
    }

    #[test]
    fn stopping_early_needs_a_fill_clock_and_a_reason_and_the_status_keeps_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        set_clock(root, "+3h", at(8, 0), false).expect("set");
        assert!(stop_clock(root, "done", at(9, 0)).is_err());
        set_clock(root, "+10h", at(8, 0), true).expect("set");
        assert!(stop_clock(root, "  ", at(9, 0)).is_err());
        stop_clock(
            root,
            "the API key is missing and nothing else is left",
            at(9, 0),
        )
        .expect("stop");
        let status = clock_status(root, at(9, 5));
        assert_eq!(
            status["stopped"]["reason"],
            json!("the API key is missing and nothing else is left")
        );
        assert!(fill_gate(root, at(9, 5)).ok);
    }

    #[test]
    fn a_clock_file_that_cannot_be_read_is_said_not_read_as_no_clock() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        for (damage, why) in [
            ("{corrupt", "it is not valid JSON"),
            ("", "it is not valid JSON"),
            ("{}", "it has no start or deadline"),
            (
                r#"{"setAt":"x","deadline":"y"}"#,
                "it has no start or deadline",
            ),
            ("[]", "it has no start or deadline"),
            ("null", "it has no start or deadline"),
            ("5", "it has no start or deadline"),
        ] {
            std::fs::write(clock_file(root), damage).expect("damage");
            let status = clock_status(root, at(9, 0));
            assert_eq!(status["state"], json!("unreadable"), "{damage}");
            assert!(
                describe(&status).contains("The clock file .100x/clock.json cannot be read"),
                "{damage}: {}",
                describe(&status)
            );
            assert!(
                describe(&status).contains(why),
                "{damage}: {}",
                describe(&status)
            );
            assert!(stop_clock(root, "tired", at(9, 0)).is_err());
        }
        std::fs::remove_file(clock_file(root)).expect("remove");
        assert_eq!(clock_status(root, at(9, 0)), json!({ "state": "none" }));
        set_clock(root, "+10h", at(9, 0), true).expect("set");
        let leftovers: Vec<String> = std::fs::read_dir(root.join(".100x"))
            .expect("listing")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn a_clock_file_with_a_non_utf8_byte_is_read_lossily() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        let now = at(9, 0);
        let deadline = now + chrono::Duration::hours(10);
        let mut bytes = format!(
            r#"{{"setAt":"{}","deadline":"{}","note":"a"#,
            now.to_rfc3339(),
            deadline.to_rfc3339()
        )
        .into_bytes();
        bytes.push(0xff);
        bytes.extend_from_slice(b"b\"}");
        std::fs::write(clock_file(root), &bytes).expect("write");
        let status = clock_status(root, now);
        assert_eq!(status["state"], json!("running"), "{}", describe(&status));

        std::fs::write(clock_file(root), [b'{', 0xff, b'}']).expect("write");
        let status = clock_status(root, now);
        assert_eq!(status["state"], json!("unreadable"));
        assert!(
            describe(&status).contains("it is not valid JSON"),
            "{}",
            describe(&status)
        );
    }

    #[test]
    fn the_clock_command_sets_reads_stops_and_clears_and_refuses_nonsense() {
        use crate::cli::tests::run_in;
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        let init = run_in(&root, &global, &["init", "--no-git"]);
        assert_eq!(init.0, 0, "{}", init.2);
        assert!(
            run_in(&root, &global, &["clock"])
                .1
                .contains("No clock is set")
        );
        assert_ne!(run_in(&root, &global, &["clock", "set"]).0, 0);
        assert_ne!(run_in(&root, &global, &["clock", "set", "whenever"]).0, 0);
        let set = run_in(&root, &global, &["clock", "set", "+45m"]);
        assert_eq!(set.0, 0, "{}", set.2);
        assert!(
            regex::Regex::new(r"Clock set\. 4[45] min left of 45 min")
                .expect("pattern")
                .is_match(&set.1),
            "{}",
            set.1
        );
        let json: Value =
            serde_json::from_str(&run_in(&root, &global, &["clock", "--json"]).1).expect("json");
        assert_eq!(json["state"], json!("running"));
        let left = json["leftMinutes"].as_i64().expect("left");
        assert!((44..=45).contains(&left), "{left}");
        assert!(
            run_in(&root, &global, &["clock", "clear"])
                .1
                .contains("Clock cleared")
        );
        assert!(
            run_in(&root, &global, &["clock"])
                .1
                .contains("No clock is set")
        );
        assert_ne!(run_in(&root, &global, &["clock", "stop", "why"]).0, 0);
        let fill = run_in(&root, &global, &["clock", "set", "+10h", "--fill"]);
        assert!(fill.1.contains("Use all of it."), "{}", fill.1);
        assert_eq!(
            serde_json::from_str::<Value>(&run_in(&root, &global, &["clock", "--json"]).1)
                .expect("json")["fill"],
            json!(true)
        );
        assert_ne!(run_in(&root, &global, &["clock", "stop"]).0, 0);
        assert!(
            run_in(&root, &global, &["clock", "stop", "nothing", "left"])
                .1
                .contains("Fill clock stopped early: nothing left")
        );
    }

    #[test]
    fn the_command_takes_the_owners_words_unchanged_with_a_fill_clock() {
        use crate::cli::tests::run_in;
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(run_in(&root, &global, &["init", "--no-git"]).0, 0);
        let set = run_in(&root, &global, &["clock", "set", "for 10 hours", "--fill"]);
        assert_eq!(set.0, 0, "{}", set.2);
        assert!(set.1.contains("Use all of it."));
        let status = run_in(&root, &global, &["clock", "status"]).1;
        assert!(
            status.contains("10 h 0 min left") || status.contains("9 h 59 min left"),
            "{status}"
        );
    }

    #[test]
    fn the_span_is_the_round_trip_of_the_record() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        project(root);
        assert!(clock_span(root).is_none());
        set_clock(root, "+2h", at(9, 0), false).expect("set");
        let span = clock_span(root).expect("span");
        assert_eq!(span.minutes, 120);
        assert_eq!(span.set_at, at(9, 0));
        let local = span.set_at.with_timezone(&Local);
        assert_eq!((local.hour(), local.minute()), (9, 0));
    }

    fn offset() -> chrono::FixedOffset {
        chrono::FixedOffset::east_opt(0).expect("offset")
    }

    #[derive(Clone, Copy)]
    struct Gap;

    impl TimeZone for Gap {
        type Offset = chrono::FixedOffset;

        fn from_offset(_: &chrono::FixedOffset) -> Self {
            Gap
        }

        fn offset_from_local_date(
            &self,
            _: &chrono::NaiveDate,
        ) -> chrono::LocalResult<Self::Offset> {
            chrono::LocalResult::Single(offset())
        }

        fn offset_from_local_datetime(
            &self,
            naive: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<Self::Offset> {
            let gap = chrono::NaiveDate::from_ymd_opt(2026, 3, 8)
                .and_then(|date| date.and_hms_opt(2, 30, 0))
                .expect("gap time");
            if *naive == gap {
                chrono::LocalResult::None
            } else {
                chrono::LocalResult::Single(offset())
            }
        }

        fn offset_from_utc_date(&self, _: &chrono::NaiveDate) -> Self::Offset {
            offset()
        }

        fn offset_from_utc_datetime(&self, _: &chrono::NaiveDateTime) -> Self::Offset {
            offset()
        }
    }

    #[test]
    fn a_local_time_in_a_dst_gap_rolls_forward_an_hour() {
        let naive = chrono::NaiveDate::from_ymd_opt(2026, 3, 8)
            .and_then(|date| date.and_hms_opt(2, 30, 0))
            .expect("gap time");
        let rolled = resolve_local(&Gap, naive).expect("rolled forward");
        assert_eq!(
            rolled.naive_local(),
            chrono::NaiveDate::from_ymd_opt(2026, 3, 8)
                .and_then(|date| date.and_hms_opt(3, 30, 0))
                .expect("rolled time")
        );

        let fixed = chrono::FixedOffset::east_opt(2 * 3600).expect("fixed");
        let plain = resolve_local(
            &fixed,
            chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
                .and_then(|date| date.and_hms_opt(9, 0, 0))
                .expect("plain time"),
        )
        .expect("fixed offset has no gap");
        assert_eq!(
            plain.naive_local().time(),
            chrono::NaiveTime::from_hms_opt(9, 0, 0).expect("time")
        );
    }

    #[test]
    fn an_iso_deadline_without_seconds_is_read_in_local_time() {
        let now = at(13, 0);
        let deadline = parse_deadline("2026-12-08T09:00", now).expect("ISO without seconds");
        let local = deadline.with_timezone(&Local);
        assert_eq!(
            local.date_naive(),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 8).expect("date")
        );
        assert_eq!((local.hour(), local.minute()), (9, 0));
        assert_eq!(
            parse_deadline("2026-12-08 09:00", now).expect("ISO without seconds and a space"),
            deadline
        );
    }

    #[test]
    fn an_iso_deadline_takes_the_forms_date_parse_accepts() {
        let now = at(13, 0);
        let utc = |hours: u32, minutes: u32, millis: u32| {
            chrono::NaiveDate::from_ymd_opt(2026, 12, 8)
                .and_then(|date| date.and_hms_milli_opt(hours, minutes, 0, millis))
                .expect("time")
                .and_utc()
        };
        assert_eq!(
            parse_deadline("2026-12-08T09:00Z", now).expect("zone"),
            utc(9, 0, 0)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00z", now).expect("lower zone"),
            utc(9, 0, 0)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00:00Z", now).expect("seconds"),
            utc(9, 0, 0)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00+02:00", now).expect("offset"),
            utc(7, 0, 0)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00:00+0200", now).expect("offset no colon"),
            utc(7, 0, 0)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00-03:00", now).expect("west offset"),
            utc(12, 0, 0)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00:00.500+02:00", now).expect("fraction and offset"),
            utc(7, 0, 500)
        );
        assert_eq!(
            parse_deadline("2026-12-08T09:00:00.123456Z", now).expect("long fraction"),
            utc(9, 0, 123)
        );
        let local = parse_deadline("2026-12-08T09:00:00.5", now).expect("fraction local");
        assert_eq!(
            local.with_timezone(&Local).naive_local(),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 8)
                .and_then(|date| date.and_hms_milli_opt(9, 0, 0, 500))
                .expect("local time")
        );
        assert!(
            parse_deadline("2026-12-08", now).is_err(),
            "upstream only reads a date with more than ten characters"
        );
    }

    #[test]
    fn clock_digits_are_ascii_only() {
        let now = at(13, 0);
        assert!(parse_deadline("١٢:٣٠", now).is_err());
        assert!(parse_deadline("for ٢ hours", now).is_err());
    }
}
