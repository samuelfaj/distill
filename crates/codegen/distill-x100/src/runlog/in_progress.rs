// Modified for Distill by Samuel Fajreldines, 2026.
//! Runs that began and have not finished (upstream `lib/in-progress.mjs`).
//!
//! A run joins the report from its first logged decision, under the id `100x finish` will use, so a
//! run that never finishes is still listed. The registry is `runs.jsonl` in the global folder.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::Fail;
use crate::gallery::registry::read_registry as registry_rows;
use crate::project::started_at;
use crate::runlog::runfile::modern;
use crate::state::status::{ago, project_status};
use crate::words::{plural, say_what};

/// No decision and no file touched for this long: the run most likely stopped.
pub const IDLE_MINUTES: u64 = 90;

fn registry_file(global: &Path) -> std::path::PathBuf {
    global.join("runs.jsonl")
}

/// SHA-1 of `data`, for the run id the registry and the tracker share.
pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks(64) {
        let mut words = [0u32; 80];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            let at = index * 4;
            *word = u32::from_be_bytes([chunk[at], chunk[at + 1], chunk[at + 2], chunk[at + 3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) =
            (state[0], state[1], state[2], state[3], state[4]);
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// The id a finished row will use: the first ten hex digits of the SHA-1 of the folder and start time.
fn run_id(root: &Path, started_at: &str) -> String {
    let digest = sha1(format!("{}\n{started_at}", root.to_string_lossy()).as_bytes());
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..10]
        .to_owned()
}

fn read_registry(global: &Path) -> Result<Vec<Value>, Fail> {
    let file = registry_file(global);
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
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
        let id = id.to_owned();
        if row.get("removed") == Some(&Value::Bool(true)) {
            rows.retain(|seen| seen.get("id").and_then(Value::as_str) != Some(id.as_str()));
        } else {
            match rows
                .iter()
                .position(|seen| seen.get("id").and_then(Value::as_str) == Some(id.as_str()))
            {
                Some(at) => rows[at] = modern(&row),
                None => rows.push(modern(&row)),
            }
        }
    }
    Ok(rows)
}

fn append_registry(global: &Path, row: &Value) -> Result<(), Fail> {
    fs::create_dir_all(global)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(registry_file(global))?;
    let size = file.metadata()?.len();
    let open = if size > 0 {
        file.seek(SeekFrom::Start(size - 1))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)?;
        last[0] != b'\n'
    } else {
        false
    };
    let line = serde_json::to_string(row).map_err(|error| Fail::new(error.to_string()))?;
    writeln!(file, "{}{line}", if open { "\n" } else { "" })?;
    Ok(())
}

/// Puts the run on the report if it is not there yet. An earlier start in the same folder stays as its own row.
pub fn track(root: &Path, global: &Path) -> Result<bool, Fail> {
    let Some(at) = started_at(root) else {
        return Ok(false);
    };
    let id = run_id(root, &at);
    let rows = read_registry(global)?;
    if rows
        .iter()
        .any(|row| row.get("id").and_then(Value::as_str) == Some(id.as_str()))
    {
        return Ok(false);
    }
    append_registry(
        global,
        &json!({
            "id": id,
            "started": true,
            "path": root.to_string_lossy(),
            "startedAt": at,
        }),
    )?;
    Ok(true)
}

const CLIP: usize = 160;

fn clip(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > CLIP {
        let cut: String = chars[..CLIP - 1].iter().collect();
        Some(format!("{}…", cut.trim_end()))
    } else {
        Some(text.to_owned())
    }
}

fn parse_ms(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.timestamp_millis())
}

/// Each folder has one run in progress: its latest start. An older start in the same
/// folder is a run that was abandoned for the next one.
fn latest_starts(global: &Path) -> Vec<Value> {
    let mut latest: Vec<(String, Value, i64)> = Vec::new();
    for row in registry_rows(global) {
        let (Some(path), Some(started_at)) = (
            row.get("path").and_then(Value::as_str),
            row.get("startedAt").and_then(Value::as_str),
        ) else {
            continue;
        };
        let Some(at) = parse_ms(started_at) else {
            continue;
        };
        match latest.iter_mut().find(|(seen, _, _)| seen == path) {
            Some((_, seen, seen_at)) if at > *seen_at => {
                *seen = row;
                *seen_at = at;
            }
            Some(_) => {}
            None => latest.push((path.to_owned(), row, at)),
        }
    }
    latest
        .into_iter()
        .map(|(_, row, _)| row)
        .filter(|row| row.get("started") == Some(&Value::Bool(true)))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressWords {
    pub state: String,
    pub go: String,
    pub asks: String,
    pub judge: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressRun {
    pub id: String,
    pub root: PathBuf,
    pub title: String,
    pub what: Option<String>,
    pub stage: Option<String>,
    pub next: Option<String>,
    pub asks: Value,
    pub rounds: Option<Value>,
    pub started_at: String,
    pub updated_at: String,
    pub idle: bool,
    pub words: ProgressWords,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InProgress {
    pub runs: Vec<ProgressRun>,
    pub older: usize,
    pub older_words: Option<String>,
}

fn number(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// How far the run has got, in the words the owner reads.
fn progress_words(run: &ProgressRun, now_ms: i64) -> ProgressWords {
    let touched = ago(&run.updated_at, now_ms);
    let state = if run.idle {
        format!("Idle, last touched {touched}. It may have stopped.")
    } else {
        format!("Working. Last touched {touched}.")
    };
    let go = format!(
        "Call `100x-continue` in {}.{}",
        run.root.display(),
        if run.idle {
            format!(
                " To drop it from this report, `100x registry remove {}`.",
                run.id
            )
        } else {
            String::new()
        }
    );
    let total = number(&run.asks, "total");
    let open = number(&run.asks, "open");
    let asks = if total > 0 {
        format!("{} of {total} closed, {open} open.", total - open)
    } else {
        "No asks written yet.".to_owned()
    };
    let judge = run.rounds.as_ref().map(|rounds| {
        let last_ready = rounds.get("lastReady");
        let said = match last_ready {
            Some(Value::Null) => "gave no answer",
            Some(Value::Bool(true)) => "said ready to ship",
            _ => "said NOT ready to ship",
        };
        format!(
            "{} of {} rounds held. The last judge {said}.",
            number(rounds, "held"),
            number(rounds, "planned")
        )
    });
    ProgressWords {
        state,
        go,
        asks,
        judge,
    }
}

fn look(global: &Path, row: &Value, now_ms: i64) -> Option<ProgressRun> {
    let root = PathBuf::from(row.get("path").and_then(Value::as_str)?);
    let status = project_status(
        &root,
        global,
        DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap_or_else(Utc::now),
    );
    if status.get("finished").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let run = match crate::project::read_run(&root) {
        Ok(run) => run,
        Err(_) => return None,
    };
    let updated_at = status
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let idle = parse_ms(&updated_at).is_some_and(|at| now_ms - at > IDLE_MINUTES as i64 * 60_000);
    let mut progress = ProgressRun {
        id: row.get("id").and_then(Value::as_str)?.to_owned(),
        root: root.clone(),
        title: run
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                root.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_default(),
        what: run
            .get("pitch")
            .and_then(Value::as_str)
            .filter(|pitch| !pitch.is_empty())
            .map(say_what)
            .filter(|what| !what.is_empty()),
        stage: clip(
            status
                .get("stage")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
        next: clip(
            status
                .get("next")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
        asks: status.get("asks").cloned().unwrap_or(Value::Null),
        rounds: status
            .get("rounds")
            .cloned()
            .filter(|value| !value.is_null()),
        started_at: row
            .get("startedAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        updated_at,
        idle,
        words: ProgressWords {
            state: String::new(),
            go: String::new(),
            asks: String::new(),
            judge: None,
        },
    };
    progress.words = progress_words(&progress, now_ms);
    Some(progress)
}

fn older_words(count: usize) -> String {
    format!(
        "{} never finished. `100x morning --all` lists {}.",
        plural(count, "older run"),
        if count == 1 { "it" } else { "them" }
    )
}

/// The runs that have started and not finished, the most recently touched first.
pub fn in_progress(global: &Path, since_hours: Option<f64>, all: bool, now_ms: i64) -> InProgress {
    let cutoff = match since_hours.filter(|hours| *hours != 0.0) {
        Some(hours) if !all => now_ms - (hours * 3_600_000.0) as i64,
        _ => 0,
    };
    let mut runs: Vec<ProgressRun> = latest_starts(global)
        .iter()
        .filter(|row| {
            row.get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| Path::new(path).join(".100x").exists())
        })
        .filter_map(|row| look(global, row, now_ms))
        .collect();
    runs.sort_by(|a, b| {
        parse_ms(&b.updated_at)
            .unwrap_or(0)
            .cmp(&parse_ms(&a.updated_at).unwrap_or(0))
    });
    let shown: Vec<ProgressRun> = runs
        .iter()
        .filter(|run| parse_ms(&run.updated_at).unwrap_or(0) >= cutoff)
        .cloned()
        .collect();
    let older = runs.len() - shown.len();
    InProgress {
        runs: shown,
        older,
        older_words: (older > 0).then(|| older_words(older)),
    }
}

/// The lines under the ranking in the terminal. Nothing at all when nothing is
/// unfinished, so a report with no loose ends is unchanged.
pub fn in_progress_lines(unfinished: &InProgress) -> Vec<String> {
    if unfinished.runs.is_empty() && unfinished.older == 0 {
        return Vec::new();
    }
    let mut lines = vec![String::new()];
    if !unfinished.runs.is_empty() {
        lines.push(format!(
            "In progress. {} not finished.",
            plural(unfinished.runs.len(), "run")
        ));
    }
    for (index, run) in unfinished.runs.iter().enumerate() {
        lines.push(format!(
            "{:02} {}.{}",
            index + 1,
            run.title,
            run.what
                .as_ref()
                .map(|what| format!(" {what}"))
                .unwrap_or_default()
        ));
        lines.push(format!("   state  {}", run.words.state));
        if let Some(stage) = &run.stage {
            lines.push(format!("   stage  {stage}"));
        }
        lines.push(format!("   asks   {}", run.words.asks));
        if let Some(judge) = &run.words.judge {
            lines.push(format!("   judge  {judge}"));
        }
        lines.push(format!("   go on  {}", run.words.go));
    }
    if unfinished.older > 0
        && let Some(more) = &unfinished.older_words
    {
        lines.push(more.clone());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn sha1_matches_the_known_vectors() {
        assert_eq!(
            sha1(b"abc")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha1(b"")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
    }

    #[test]
    fn a_run_is_tracked_once_and_a_start_row_gives_its_start_time() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        let global = temp.path().join("global");
        std::fs::write(
            project.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        assert!(track(&project, &global).expect("track"));
        assert!(!track(&project, &global).expect("track"));
        let rows = read_registry(&global).expect("registry");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("started"), Some(&Value::Bool(true)));
        assert_eq!(
            rows[0].get("startedAt").and_then(Value::as_str),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(
            rows[0].get("id").and_then(Value::as_str).map(str::len),
            Some(10)
        );
    }

    #[test]
    fn the_global_folder_is_x100_home_and_keeps_the_same_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        std::fs::write(
            project.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        let global = temp.path().join("global");
        track(&project, &global).expect("track");
        assert!(global.join("runs.jsonl").exists());
    }

    fn begun(temp: &tempfile::TempDir, name: &str) -> (PathBuf, PathBuf) {
        let project = temp.path().join(name);
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        std::fs::write(
            project.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        let global = temp.path().join("global");
        track(&project, &global).expect("track");
        (project, global)
    }

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as i64
    }

    #[test]
    fn a_run_that_has_begun_and_not_finished_is_listed_with_where_it_stands() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (project, global) = begun(&temp, "kana");
        let unfinished = in_progress(&global, Some(18.0), false, now_ms());
        assert_eq!(unfinished.runs.len(), 1);
        let run = &unfinished.runs[0];
        assert_eq!(run.title, "kana");
        assert_eq!(run.what, None);
        assert!(!run.idle);
        assert!(run.words.state.starts_with("Working. Last touched "));
        assert_eq!(run.words.asks, "No asks written yet.");
        assert!(
            run.words
                .go
                .starts_with(&format!("Call `100x-continue` in {}.", project.display()))
        );
        assert!(
            in_progress_lines(&unfinished).contains(&"   asks   No asks written yet.".to_owned())
        );
    }

    #[test]
    fn a_run_whose_run_json_is_broken_is_not_listed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (project, global) = begun(&temp, "kana");
        std::fs::write(project.join(".100x/run.json"), "{oops").expect("broken run");
        let unfinished = in_progress(&global, Some(18.0), false, now_ms());
        assert!(unfinished.runs.is_empty());
    }

    #[test]
    fn a_run_nobody_touched_for_hours_is_idle_and_says_how_to_drop_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (_project, global) = begun(&temp, "kana");
        let id = registry_rows(&global)[0]["id"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let unfinished = in_progress(&global, Some(18.0), false, now_ms() + 3 * 3_600_000);
        assert!(unfinished.runs[0].idle);
        assert_eq!(
            unfinished.runs[0].words.state,
            "Idle, last touched 3 hours ago. It may have stopped."
        );
        assert!(
            unfinished.runs[0]
                .words
                .go
                .contains(&format!("`100x registry remove {id}`."))
        );
    }

    #[test]
    fn a_run_left_alone_longer_than_the_window_is_counted_and_all_lists_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (_project, global) = begun(&temp, "kana");
        let later = now_ms() + 3 * 24 * 3_600_000;
        let window = in_progress(&global, Some(18.0), false, later);
        assert!(window.runs.is_empty());
        assert_eq!(window.older, 1);
        assert_eq!(
            window.older_words.as_deref(),
            Some("1 older run never finished. `100x morning --all` lists it.")
        );
        let all = in_progress(&global, Some(18.0), true, later);
        assert_eq!(all.runs.len(), 1);
        assert_eq!(all.older, 0);
    }

    #[test]
    fn a_folder_that_began_a_second_run_is_listed_once_for_the_run_in_progress() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (project, global) = begun(&temp, "kana");
        let first = registry_rows(&global)[0].clone();
        append_registry(
            &global,
            &json!({
                "id": "earlier",
                "started": true,
                "path": project.to_string_lossy(),
                "startedAt": "2025-11-20T08:00:00.000Z"
            }),
        )
        .expect("earlier");
        let unfinished = in_progress(&global, Some(18.0), true, now_ms());
        assert_eq!(unfinished.runs.len(), 1);
        assert_ne!(unfinished.runs[0].id, "earlier");
        assert_eq!(unfinished.runs[0].id, first["id"].as_str().unwrap_or(""));
        assert_eq!(unfinished.older, 0);
    }

    #[test]
    fn a_project_whose_folder_is_gone_is_left_off_without_a_word() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (project, global) = begun(&temp, "kana");
        std::fs::remove_dir_all(&project).expect("remove");
        let unfinished = in_progress(&global, Some(18.0), false, now_ms());
        assert!(unfinished.runs.is_empty());
        assert_eq!(unfinished.older, 0);
    }
}
