// Modified for Distill by Samuel Fajreldines, 2026.
//! The registry of finished runs, `runs.jsonl` (upstream `lib/registry.mjs`).

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local, SecondsFormat, TimeZone, Utc};
use regex::Regex;
use serde_json::{Map, Value};

use crate::project::must_not_break::{CHECK_STATUS, must_not_break_list};
use crate::runlog::runfile::modern;

use super::score::compare_entries;

/// `~/.100x/runs.jsonl`, one line per finished run.
pub fn registry_file(global: &Path) -> PathBuf {
    global.join("runs.jsonl")
}

/// The id a finished row will use: the first ten hex digits of the SHA-1 of the folder and start time.
pub fn run_id(root: &Path, started_at: &str) -> String {
    let digest = crate::runlog::in_progress::sha1(
        format!("{}\n{started_at}", root.to_string_lossy()).as_bytes(),
    );
    digest[..5]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now_iso() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default();
    DateTime::<Utc>::from_timestamp_millis(now)
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// The registry is append only: parallel runs finish at the same time, and a read,
/// change, rewrite cycle loses rows. A row starts on a new line when a crash left the
/// last line unfinished, so it is never swallowed by it.
fn append(global: &Path, row: &Value) -> Result<(), crate::Fail> {
    fs::create_dir_all(global)?;
    let file = registry_file(global);
    let mut handle = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&file)?;
    let size = handle.metadata()?.len();
    let open = if size > 0 {
        handle.seek(SeekFrom::Start(size - 1))?;
        let mut last = [0u8; 1];
        handle.read_exact(&mut last)?;
        last[0] != b'\n'
    } else {
        false
    };
    let line = serde_json::to_string(row).map_err(|error| crate::Fail::new(error.to_string()))?;
    write_row(&mut handle, if open { "\n" } else { "" }, &line)?;
    Ok(())
}

/// A row and its newline go out in one write, as upstream's one `writeSync` does,
/// so another process appending its row cannot land between them.
fn write_row(handle: &mut impl Write, prefix: &str, line: &str) -> std::io::Result<()> {
    handle.write_all(format!("{prefix}{line}\n").as_bytes())
}

/// Every current row, keeping the last row per id; a row with `removed` set drops that id.
pub fn read_registry(global: &Path) -> Vec<Value> {
    let file = registry_file(global);
    // Upstream reads as utf8 and replaces each bad byte, which keeps every other row.
    let Ok(bytes) = fs::read(&file) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut rows: Vec<Value> = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        if row.get("removed") == Some(&Value::Bool(true)) {
            rows.retain(|seen| seen.get("id").and_then(Value::as_str) != Some(id));
        } else {
            match rows
                .iter()
                .position(|seen| seen.get("id").and_then(Value::as_str) == Some(id))
            {
                Some(at) => rows[at] = modern(&row),
                None => rows.push(modern(&row)),
            }
        }
    }
    rows
}

pub fn upsert(global: &Path, entry: &Value) -> Result<Value, crate::Fail> {
    append(global, entry)?;
    Ok(entry.clone())
}

/// Drops a run. Returns how many rows it removed, so a second call says zero.
pub fn remove(global: &Path, id: &str) -> Result<usize, crate::Fail> {
    if !read_registry(global)
        .iter()
        .any(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
    {
        return Ok(0);
    }
    let mut row = Map::new();
    row.insert("id".to_owned(), Value::String(id.to_owned()));
    row.insert("removed".to_owned(), Value::Bool(true));
    row.insert("at".to_owned(), Value::String(now_iso()));
    append(global, &Value::Object(row))?;
    Ok(1)
}

const VERDICTS: [&str; 3] = ["ship", "fine", "dud"];
const TEXT_FIELDS: [&str; 8] = [
    "title",
    "pitch",
    "moment",
    "verdictWhy",
    "path",
    "heroRel",
    "runCmd",
    "finishedAt",
];

pub(super) fn parse_ms(text: &str) -> Option<i64> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Some(at.timestamp_millis());
    }
    // `Date.parse` reads a date alone as UTC midnight.
    if let Ok(date) = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return date
            .and_hms_opt(0, 0, 0)
            .map(|at| at.and_utc().timestamp_millis());
    }
    // A time with no zone is local, as `Date.parse` reads it.
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f"))
        .ok()?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|at| at.timestamp_millis())
}

fn is_nan(at: Option<i64>) -> bool {
    at.is_none()
}

fn finite(value: Option<&Value>) -> bool {
    value.and_then(Value::as_f64).is_some_and(f64::is_finite)
}

/// What the ranking and the morning page read from every row are there and the right
/// shape. A damaged row is left out and named, because one must not take down the page.
pub fn row_problem(row: &Value) -> Option<String> {
    let row = modern(row);
    for key in TEXT_FIELDS {
        let present = row
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
        if !present {
            return Some(format!("{key} is missing"));
        }
    }
    let verdict = row.get("verdict").and_then(Value::as_str);
    if !verdict.is_some_and(|word| VERDICTS.contains(&word)) {
        let shown = match row.get("verdict") {
            Some(value) => serde_json::to_string(value).unwrap_or_default(),
            None => "undefined".to_owned(),
        };
        return Some(format!("verdict is {shown}, not ship, fine or dud"));
    }
    if is_nan(
        row.get("finishedAt")
            .and_then(Value::as_str)
            .and_then(parse_ms),
    ) {
        return Some("finishedAt is not a date".to_owned());
    }
    if row
        .pointer("/review/status")
        .and_then(Value::as_str)
        .is_none()
    {
        return Some("review is missing".to_owned());
    }
    if let Some(matrix) = row.get("matrix").filter(|value| !value.is_null())
        && !(finite(matrix.pointer("/totals/broken")) && finite(matrix.pointer("/totals/weak")))
    {
        return Some("the screen size counts are not numbers".to_owned());
    }
    if must_not_break_list(Some(&row)).iter().any(|check| {
        !CHECK_STATUS.contains(&check.get("status").and_then(Value::as_str).unwrap_or(""))
    }) {
        return Some(format!(
            "a check has no status of {}",
            CHECK_STATUS.join(", ")
        ));
    }
    if let Some(why) = row.pointer("/review/rounds/why")
        && !(why.as_array().is_some_and(|reasons| {
            reasons.iter().all(|reason| {
                reason
                    .get("title")
                    .and_then(Value::as_str)
                    .is_some_and(|title| !title.trim().is_empty())
            })
        }))
    {
        return Some("the stored reasons are not a list of titles".to_owned());
    }
    None
}

fn named() -> &'static Mutex<HashSet<String>> {
    static NAMED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    NAMED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn usable(global: &Path, row: &Value) -> bool {
    let Some(problem) = row_problem(row) else {
        return true;
    };
    let id = row.get("id").and_then(Value::as_str).unwrap_or("");
    let mut seen = named().lock().expect("registry warning set");
    if seen.insert(id.to_owned()) {
        eprintln!(
            "warn  left out the registry row {id} in {}: {problem}. The other runs are shown. `100x registry remove {id}` drops it.",
            registry_file(global).display()
        );
    }
    false
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// A run that finished before the row kept its mode is still a mockup when its folder
/// has the mockup's file.
fn with_mode(entry: &Value) -> Value {
    if truthy(entry.get("mode")) {
        return entry.clone();
    }
    let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
    if !Path::new(path).join("MOCKUP.md").exists() {
        return entry.clone();
    }
    let mut entry = entry.clone();
    if let Some(object) = entry.as_object_mut() {
        object.insert("mode".to_owned(), Value::String("mockup".to_owned()));
    }
    entry
}

fn finished_rows(global: &Path) -> Vec<Value> {
    read_registry(global)
        .into_iter()
        .filter(|row| row.get("started") != Some(&Value::Bool(true)))
        .collect()
}

fn cutoff(since_hours: Option<f64>, all: bool, now_ms: i64) -> i64 {
    match since_hours.filter(|hours| *hours != 0.0) {
        Some(hours) if !all => now_ms - (hours * 3_600_000.0) as i64,
        _ => 0,
    }
}

/// The finished rows in the window, ranked.
pub fn select(global: &Path, since_hours: Option<f64>, all: bool, now_ms: i64) -> Vec<Value> {
    let cutoff = cutoff(since_hours, all, now_ms);
    let mut entries: Vec<Value> = finished_rows(global)
        .iter()
        .map(modern)
        .filter(|entry| usable(global, entry))
        .filter(|entry| {
            entry
                .get("finishedAt")
                .and_then(Value::as_str)
                .and_then(parse_ms)
                .is_some_and(|at| at >= cutoff)
        })
        .map(|entry| with_mode(&entry))
        .collect();
    entries.sort_by(compare_entries);
    entries
}

/// The finished rows in the window, ranked, with now taken from the clock.
pub fn select_now(global: &Path, since_hours: Option<f64>, all: bool) -> Vec<Value> {
    select(global, since_hours, all, Utc::now().timestamp_millis())
}

/// How many rows in the window `select` leaves out as damaged.
pub fn count_left_out(global: &Path, since_hours: Option<f64>, all: bool, now_ms: i64) -> usize {
    let cutoff = cutoff(since_hours, all, now_ms);
    finished_rows(global)
        .iter()
        .filter(|row| {
            row_problem(row).is_some()
                && row
                    .get("finishedAt")
                    .and_then(Value::as_str)
                    .and_then(parse_ms)
                    .is_none_or(|at| at >= cutoff)
        })
        .count()
}

/// `18h`, `2d` or a bare number of hours; `None` when it is not one.
pub fn parse_window(text: &str) -> Option<f64> {
    static WINDOW: OnceLock<Regex> = OnceLock::new();
    let hit = WINDOW
        .get_or_init(|| Regex::new(r"^(\d+(?:\.\d+)?)(h|d)?$").expect("valid window regex"))
        .captures(text.trim())?;
    let number: f64 = hit[1].parse().ok()?;
    Some(
        number
            * if hit.get(2).map(|unit| unit.as_str()) == Some("d") {
                24.0
            } else {
                1.0
            },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    #[derive(Default)]
    struct Chunks(Vec<Vec<u8>>);

    impl Write for Chunks {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.push(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn temp_global() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn entry(id: &str, extra: Value) -> Value {
        let mut row = json!({
            "id": id,
            "title": id,
            "verdict": "fine",
            "finishedAt": "2026-11-15T00:00:00.000Z"
        });
        if let (Some(row), Some(extra)) = (row.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                row.insert(key.clone(), value.clone());
            }
        }
        row
    }

    fn complete(id: &str, extra: Value) -> Value {
        entry(id, {
            let mut base = json!({
                "pitch": "A pitch.",
                "moment": "The moment.",
                "verdictWhy": "Because.",
                "path": "/tmp/project",
                "heroRel": ".100x/shots/x/hero.png",
                "runCmd": "npm run dev",
                "review": { "status": "reviewed" }
            });
            if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    base.insert(key.clone(), value.clone());
                }
            }
            base
        })
    }

    #[test]
    fn finished_at_accepts_the_date_forms_date_parse_reads() {
        assert!(parse_ms("2026-11-15").is_some(), "date alone");
        assert!(parse_ms("2026-11-15T03:00").is_some(), "time, no zone");
        assert!(
            parse_ms("2026-11-15T03:00:00").is_some(),
            "seconds, no zone"
        );
        assert!(parse_ms("2026-11-15T03:00:00.000Z").is_some(), "UTC");
        assert!(parse_ms("2026-11-15T03:00:00+01:00").is_some(), "offset");
        assert!(parse_ms("not a date").is_none());
    }

    #[test]
    fn the_same_run_finishing_twice_keeps_the_latest_version_once() {
        let temp = temp_global();
        let global = temp.path();
        upsert(global, &complete("a", json!({ "title": "first" }))).expect("a");
        upsert(global, &complete("b", json!({}))).expect("b");
        upsert(global, &complete("a", json!({ "title": "second" }))).expect("a again");
        let entries = read_registry(global);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries
                .iter()
                .find(|entry| entry["id"] == "a")
                .and_then(|entry| entry.get("title"))
                .and_then(Value::as_str),
            Some("second")
        );
    }

    #[test]
    fn remove_drops_a_run_reports_how_many_and_a_later_finish_brings_it_back() {
        let temp = temp_global();
        let global = temp.path();
        upsert(global, &complete("a", json!({}))).expect("a");
        upsert(global, &complete("b", json!({}))).expect("b");
        assert_eq!(remove(global, "a").expect("remove"), 1);
        assert_eq!(remove(global, "a").expect("remove again"), 0);
        assert_eq!(
            read_registry(global)
                .iter()
                .map(|entry| entry["id"].as_str().unwrap_or(""))
                .collect::<Vec<_>>(),
            ["b"]
        );
        upsert(global, &complete("a", json!({}))).expect("a again");
        let mut ids: Vec<String> = read_registry(global)
            .iter()
            .map(|entry| entry["id"].as_str().unwrap_or("").to_owned())
            .collect();
        ids.sort();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn a_row_and_its_newline_go_out_in_one_write() {
        let mut chunks = Chunks::default();
        write_row(&mut chunks, "", "{\"id\":\"a\"}").expect("write");
        assert_eq!(chunks.0, [b"{\"id\":\"a\"}\n".to_vec()]);
    }

    #[test]
    fn a_row_without_a_verdict_is_named_undefined_like_upstream() {
        let mut row = complete("a", json!({}));
        row.as_object_mut().expect("row").remove("verdict");
        assert_eq!(
            row_problem(&row),
            Some("verdict is undefined, not ship, fine or dud".to_owned())
        );
        assert_eq!(
            row_problem(&complete("b", json!({ "verdict": null }))),
            Some("verdict is null, not ship, fine or dud".to_owned())
        );
    }

    #[test]
    fn a_half_written_line_from_a_crash_is_skipped_and_does_not_swallow_the_next_run() {
        let temp = temp_global();
        let global = temp.path();
        upsert(global, &complete("a", json!({}))).expect("a");
        fs::OpenOptions::new()
            .append(true)
            .open(registry_file(global))
            .expect("open")
            .write_all(b"{\"id\":\"torn\",\"title\":\"cut off here")
            .expect("torn");
        upsert(global, &complete("b", json!({}))).expect("b");
        let mut ids: Vec<String> = read_registry(global)
            .iter()
            .map(|entry| entry["id"].as_str().unwrap_or("").to_owned())
            .collect();
        ids.sort();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn a_bad_byte_in_one_row_does_not_hide_the_others() {
        let temp = temp_global();
        let global = temp.path();
        upsert(global, &complete("a", json!({}))).expect("a");
        fs::OpenOptions::new()
            .append(true)
            .open(registry_file(global))
            .expect("open")
            .write_all(b"{\"id\":\"t\",\"title\":\"\xC3\n")
            .expect("bad byte");
        let ids: Vec<String> = read_registry(global)
            .iter()
            .map(|entry| entry["id"].as_str().unwrap_or("").to_owned())
            .collect();
        assert_eq!(ids, ["a"]);
    }

    #[test]
    fn a_damaged_row_is_named_and_left_out_while_the_others_are_shown() {
        let temp = temp_global();
        let global = temp.path();
        upsert(global, &complete("good", json!({}))).expect("good");
        upsert(global, &entry("bad", json!({}))).expect("bad");
        assert_eq!(
            row_problem(&entry("bad", json!({}))),
            Some("pitch is missing".to_owned())
        );
        let shown = select(global, None, true, 0);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0]["id"], "good");
        assert_eq!(count_left_out(global, None, true, 0), 1);
    }

    #[test]
    fn the_window_since_days_and_hours_keeps_the_newest_rows() {
        let temp = temp_global();
        let global = temp.path();
        upsert(
            global,
            &complete("old", json!({ "finishedAt": "2026-11-14T00:00:00.000Z" })),
        )
        .expect("old");
        upsert(
            global,
            &complete("new", json!({ "finishedAt": "2026-11-15T00:00:00.000Z" })),
        )
        .expect("new");
        let now = DateTime::parse_from_rfc3339("2026-11-15T12:00:00Z")
            .expect("now")
            .timestamp_millis();
        assert_eq!(select(global, Some(18.0), false, now).len(), 1);
        assert_eq!(select(global, Some(2.0 * 24.0), false, now).len(), 2);
        assert_eq!(select(global, None, true, now).len(), 2);
    }

    #[test]
    fn parse_window_reads_hours_days_and_a_bare_number() {
        assert_eq!(parse_window("18h"), Some(18.0));
        assert_eq!(parse_window("2d"), Some(48.0));
        assert_eq!(parse_window(" 1.5 "), Some(1.5));
        assert_eq!(parse_window("soon"), None);
    }
}
