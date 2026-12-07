// Modified for Distill by Samuel Fajreldines, 2026.
//! What the Distill harness enforces in 100x mode, read from the same files
//! the `100x` command writes. Nothing here runs a ledger row's command or
//! calls a model: the harness only reads, and the model runs the checks.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::verify::{self, RowState};

/// The folder whose `verify/ledger.tsv` covers work in `cwd`, found the way
/// `100x verify` finds it: the 100x project, else the git top level, else `cwd`.
pub fn ledger_root(cwd: &Path, global: &Path) -> PathBuf {
    if let Some(found) = crate::paths::find_project_root(cwd, global) {
        return found;
    }
    match crate::git::git(cwd, &["rev-parse", "--show-toplevel"]) {
        Some(top) => PathBuf::from(top),
        None => cwd.to_path_buf(),
    }
}

/// `path` relative to `root` with `/`, or `None` when it is outside `root`.
pub fn relative_to(root: &Path, path: &Path) -> Option<String> {
    let root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path = match (
        path.parent()
            .and_then(|parent| dunce::canonicalize(parent).ok()),
        path.file_name(),
    ) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    };
    path.strip_prefix(&root)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

/// Whether property checks are on for `root`: `verify.enabled` (true unless
/// the owner turned it off; a settings file that does not parse counts as on,
/// as upstream `verifyOn`), and the run is not a mockup, which skips them.
pub fn verify_enabled(root: &Path, global: &Path) -> bool {
    let mockup = fs::read_to_string(root.join(".100x/run.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|run| run.get("mode").and_then(Value::as_str) == Some("mockup"));
    !mockup && crate::project::prompt::verify_on(root, global)
}

fn changed_code_files(root: &Path, changed: &[String]) -> Vec<String> {
    let mut files: Vec<String> = changed
        .iter()
        .map(|file| file.replace('\\', "/"))
        .filter(|file| verify::is_code_file(file) && root.join(file).is_file())
        .collect();
    files.sort();
    files.dedup();
    files
}

fn what_to_do(state: RowState, id: &str) -> String {
    match state {
        RowState::Stale => format!(
            "the code it covers changed. Read the change, update the check from the code, run `100x verify run {id}`, \
             seed one defect and watch it fail, then `100x verify sync {id} --note \"<what you read>\"`"
        ),
        RowState::Broken => format!(
            "its last run failed. Replay the counterexample against the code, fix the code or the model, \
             then `100x verify run {id}`"
        ),
        RowState::Unproven => {
            format!("it has never failed on a planted defect. Run `100x verify mutate {id}`")
        }
        RowState::Unchecked => format!("it has never run. Run `100x verify run {id}`"),
        RowState::Holds | RowState::Waived => String::new(),
    }
}

/// The proof gaps of a turn that changed `changed` (paths relative to
/// `root`): a changed code file no rule covers, and a rule covering a changed
/// file that does not hold. Empty when property checks are off.
pub fn proof_gaps(root: &Path, global: &Path, changed: &[String]) -> Vec<String> {
    let files = changed_code_files(root, changed);
    if files.is_empty() || !verify_enabled(root, global) {
        return Vec::new();
    }
    let rows = verify::read_ledger(root);
    let mut gaps = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for file in &files {
        let covering = verify::covering(&rows, file);
        if covering.is_empty() {
            gaps.push(format!(
                "NO RULE {file}: state its properties and record them (`100x ref properties`), \
                 or record that it has nothing to state with `100x verify waive {file} --why \"<reason>\"`."
            ));
            continue;
        }
        for row in covering {
            let id = row.get("id").map_or("", String::as_str);
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let state = match verify::row_state(root, row) {
                Ok(state) => state,
                Err(error) => {
                    gaps.push(format!(
                        "rule `{id}` covering {file} cannot be checked: {}.",
                        error.message
                    ));
                    continue;
                }
            };
            if !matches!(state, RowState::Holds | RowState::Waived) {
                gaps.push(format!(
                    "rule `{id}` covering {file} is {}: {}.",
                    state.as_str(),
                    what_to_do(state, id)
                ));
            }
        }
    }
    gaps
}

/// One line for the final message: how the changed code is covered, by level.
pub fn proof_summary(root: &Path, global: &Path, changed: &[String]) -> Option<String> {
    let files = changed_code_files(root, changed);
    if files.is_empty() {
        return None;
    }
    if !verify_enabled(root, global) {
        return Some(
            "Proof: property checks are off for this project, so nothing was verified.".to_owned(),
        );
    }
    let rows = verify::read_ledger(root);
    let mut levels: BTreeMap<String, usize> = BTreeMap::new();
    let mut held = std::collections::BTreeSet::new();
    let (mut waived, mut open, mut uncovered) = (0, 0, 0);
    for file in &files {
        let covering = verify::covering(&rows, file);
        if covering.is_empty() {
            uncovered += 1;
        }
        for row in covering {
            let id = row.get("id").cloned().unwrap_or_default();
            if !held.insert(id) {
                continue;
            }
            match verify::row_state(root, row) {
                Ok(RowState::Holds) => {
                    *levels
                        .entry(row.get("level").cloned().unwrap_or_default())
                        .or_default() += 1
                }
                Ok(RowState::Waived) => waived += 1,
                _ => open += 1,
            }
        }
    }
    let holding: usize = levels.values().sum();
    let by_level = levels
        .iter()
        .map(|(level, count)| format!("{count} {level}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut parts = vec![if holding == 0 {
        "no rule holds".to_owned()
    } else {
        format!(
            "{holding} {} ({by_level})",
            if holding == 1 {
                "rule holds"
            } else {
                "rules hold"
            }
        )
    }];
    if waived > 0 {
        parts.push(format!("{waived} waived"));
    }
    if open > 0 {
        parts.push(format!("{open} not holding"));
    }
    if uncovered > 0 {
        parts.push(format!(
            "{uncovered} changed code {} with no rule",
            if uncovered == 1 { "file" } else { "files" }
        ));
    }
    Some(format!("Proof: {}.", parts.join(", ")))
}

/// The notice a write gets: `NO RULE` for a code file no rule covers, or the
/// rules a write to a covered file puts out of date. `None` for other files.
pub fn write_notice(root: &Path, global: &Path, relative: &str) -> Option<String> {
    let relative = relative.replace('\\', "/");
    if !verify::is_code_file(&relative) || !verify_enabled(root, global) {
        return None;
    }
    let rows = verify::read_ledger(root);
    let covering = verify::covering(&rows, &relative);
    if covering.is_empty() {
        return Some(format!(
            "100x: NO RULE {relative}. No rule covers this code. Before this turn ends, state its properties and \
             record them (`100x ref properties`), or record that it has nothing to state with \
             `100x verify waive {relative} --why \"<reason>\"`."
        ));
    }
    let ids: Vec<&str> = covering
        .iter()
        .filter(|row| row.get("kind").map(String::as_str) != Some("waived"))
        .filter_map(|row| row.get("id").map(String::as_str))
        .collect();
    (!ids.is_empty()).then(|| {
        format!(
            "100x: this changes code covered by {}. They are stale until you run them and sync them \
             (`100x verify run <id>`, then `100x verify sync <id> --note \"<what you read>\"`).",
            ids.iter().map(|id| format!("`{id}`")).collect::<Vec<_>>().join(", ")
        )
    })
}

/// An open 100x run: a project folder with `.100x/` and no `finished.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRun {
    pub root: PathBuf,
    pub stage: Option<String>,
    pub next: Option<String>,
}

fn state_line(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix(key)
                .map(|rest| rest.trim().to_owned())
        })
        .filter(|value| !value.is_empty())
}

/// The open run at or above `cwd`, if any.
pub fn open_run(cwd: &Path, global: &Path) -> Option<OpenRun> {
    let root = crate::paths::find_project_root(cwd, global)?;
    if root.join(".100x/finished.json").exists() {
        return None;
    }
    let state = fs::read_to_string(root.join(".100x/STATE.md")).unwrap_or_default();
    Some(OpenRun {
        stage: state_line(&state, "Stage:"),
        next: state_line(&state, "Next:"),
        root,
    })
}

/// Continuations of one user turn the run driver allows before it hands the
/// turn back to the owner.
pub const MAX_CONTINUATIONS: u32 = 40;

/// The reminder that keeps an open run going.
pub fn continuation_reminder(run: &OpenRun, round: u32) -> String {
    let mut text = format!(
        "The 100x run in {} is still open (continuation {round} of {MAX_CONTINUATIONS}).",
        run.root.display()
    );
    if let Some(stage) = &run.stage {
        text.push_str(&format!(" Stage: {stage}."));
    }
    match &run.next {
        Some(next) => text.push_str(&format!(" Next, from .100x/STATE.md: {next}")),
        None => text.push_str(
            " .100x/STATE.md names no next step: read it and `100x status`, then continue.",
        ),
    }
    text.push_str(
        " Keep working through the pipeline. The run ends only when `100x finish` succeeds; send its output as \
         the final message. If you need the owner's answer, ask one short question and end the turn.",
    );
    text
}

/// Whether a final message hands the turn to the owner with a question: the
/// last non-empty paragraph, outside code fences, contains a `?`. An option
/// list counts only when one of its items holds a `?`: a question followed by
/// a blank line and `1. A` / `- A` choices still asks it, and so does
/// `- Postgres?` / `- SQLite?`.
pub fn asks_the_owner(final_message: &str) -> bool {
    let mut paragraph: Vec<&str> = Vec::new();
    let mut last: Vec<&str> = Vec::new();
    let mut in_fence = false;
    for line in final_message.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.trim().is_empty() {
            if !paragraph.is_empty() {
                let done = std::mem::take(&mut paragraph);
                if asks_in(&done) {
                    last = done;
                }
            }
        } else {
            paragraph.push(line);
        }
    }
    if !paragraph.is_empty() && asks_in(&paragraph) {
        last = paragraph;
    }
    last.iter().any(|line| has_question(line))
}

/// Whether the paragraph can carry the question: prose always can, and a list
/// only when one of its items holds a `?`.
fn asks_in(paragraph: &[&str]) -> bool {
    !is_list(paragraph) || paragraph.iter().any(|line| has_question(line))
}

/// Whether `line` holds a `?` outside an inline code span: a `?` in `code` is
/// syntax, not a question to the owner.
fn has_question(line: &str) -> bool {
    let mut rest = line;
    loop {
        let Some(start) = rest.find('`') else {
            return holds_question(rest);
        };
        if holds_question(&rest[..start]) {
            return true;
        }
        let ticks = rest[start..]
            .bytes()
            .take_while(|byte| *byte == b'`')
            .count();
        let after = &rest[start + ticks..];
        match after.find(&rest[start..start + ticks]) {
            Some(end) => rest = &after[end + ticks..],
            // No closing run: the backticks are literal text.
            None => return holds_question(after),
        }
    }
}

/// Whether `text` holds a `?` that asks something: one followed by nothing,
/// whitespace or closing punctuation. A `?` inside a URL query (`?tab=1`) is
/// part of an address, not a question to the owner.
fn holds_question(text: &str) -> bool {
    text.match_indices('?')
        .any(|(index, _)| match text[index + 1..].chars().next() {
            None => true,
            Some(next) => {
                next.is_whitespace() || matches!(next, ')' | ']' | '"' | '\'' | '*' | '_')
            }
        })
}

/// Whether every line of the paragraph is an option: `1. A`, `1) A`, `- A`,
/// `* A` or `+ A`.
fn is_list(paragraph: &[&str]) -> bool {
    paragraph.iter().all(|line| {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix(['-', '*', '+']) {
            return rest.is_empty() || rest.starts_with(char::is_whitespace);
        }
        let digits = line.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        let rest = &line[digits..];
        rest.strip_prefix('.')
            .or_else(|| rest.strip_prefix(')'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

/// Records a subagent that ran for a project in `.100x/helpers.jsonl`, in the
/// upstream format, so `100x review-verify` and the solo check read what ran.
pub fn record_helper(root: &Path, entry: &HelperRecord<'_>) -> std::io::Result<()> {
    let dir = root.join(".100x");
    if !dir.is_dir() {
        return Ok(());
    }
    let line = json!({
        "at": crate::tsv::timestamp(chrono::Utc::now()),
        "agentId": entry.agent_id,
        "type": entry.subagent_type,
        "model": entry.model,
        "requested": entry.requested,
        "builder": entry.builder,
        "task": entry.task,
        "status": entry.status,
        "seconds": entry.seconds,
        "source": "distill",
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("helpers.jsonl"))?;
    let mut text = line.to_string();
    text.push('\n');
    file.write_all(text.as_bytes())
}

/// Writes a receipt for a finished subagent at `<global>/receipts/<agentId>.json`,
/// in the upstream receipt format and sealed with this machine's key, so
/// `100x eval bakeoff mark --receipt` reads the model that really ran.
pub fn write_receipt(
    global: &Path,
    entry: &HelperRecord<'_>,
    tokens: Option<u64>,
) -> Result<PathBuf, crate::Fail> {
    let safe: String = entry
        .agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let file = global.join("receipts").join(format!("{safe}.json"));
    let requested = entry.requested.unwrap_or(entry.model);
    let body = json!({
        "version": 1,
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "status": entry.status,
        "requested": { "id": requested, "params": [] },
        "ran": { "id": entry.model, "params": [] },
        "modelCheck": if requested == entry.model { "ok" } else { "mismatch" },
        "differences": [],
        "seconds": entry.seconds,
        "tokens": tokens,
        "agentId": entry.agent_id,
        "runId": entry.agent_id,
        "sdkVersion": "distill",
    });
    crate::jsonfile::write(&file, &body)?;
    crate::seal::seal_file(global, &file)?;
    Ok(file)
}

/// The file name and bytes of the `100x` shim, for `windows` or for a POSIX
/// shell. A `%` in the executable path is doubled for `cmd`, which would
/// otherwise read it as the start of a variable. On unix the path keeps its
/// raw bytes: a file name that is not UTF-8 still names the executable.
fn shim_script(exe: &Path, windows: bool) -> (&'static str, Vec<u8>) {
    if windows {
        let exe = exe.to_string_lossy();
        (
            "100x.cmd",
            format!("@echo off\r\n\"{}\" x100 %*\r\n", exe.replace('%', "%%")).into_bytes(),
        )
    } else {
        let mut script = b"#!/bin/sh\nexec '".to_vec();
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            for &byte in exe.as_os_str().as_bytes() {
                if byte == b'\'' {
                    script.extend_from_slice(b"'\\''");
                } else {
                    script.push(byte);
                }
            }
        }
        #[cfg(not(unix))]
        {
            let exe = exe.to_string_lossy();
            script.extend_from_slice(exe.replace('\'', "'\\''").as_bytes());
        }
        script.extend_from_slice(b"' x100 \"$@\"\n");
        ("100x", script)
    }
}

/// Writes `<global>/bin/100x` (and `100x.cmd` on Windows), which runs
/// `<exe> x100`, and returns the folder to put first on a shell's PATH.
pub fn install_shim(global: &Path, exe: &Path) -> std::io::Result<PathBuf> {
    let dir = global.join("bin");
    fs::create_dir_all(&dir)?;
    let (name, script) = shim_script(exe, cfg!(windows));
    let path = dir.join(name);
    if fs::read(&path).ok().as_deref() != Some(script.as_slice()) {
        let temp = dir.join(format!(".{name}.{}", std::process::id()));
        let result = (|| -> std::io::Result<()> {
            fs::write(&temp, &script)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&temp, fs::Permissions::from_mode(0o755))?;
            }
            fs::rename(&temp, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result?;
    }
    Ok(dir)
}

/// The shim folder for a shell's PATH, when the shim exists.
pub fn shim_dir() -> Option<PathBuf> {
    shim_dir_in(&crate::paths::global_dir())
}

/// The shim folder under `global`, or none when it cannot go on PATH whole.
fn shim_dir_in(global: &Path) -> Option<PathBuf> {
    let dir = global.join("bin");
    let name = if cfg!(windows) { "100x.cmd" } else { "100x" };
    if !dir.join(name).is_file() {
        return None;
    }
    // A folder whose name holds the PATH separator would add a relative entry
    // to PATH, which a later `cd` would let shadow `100x`.
    let mut parts = std::env::split_paths(dir.as_os_str());
    (parts.next().as_deref() == Some(dir.as_path()) && parts.next().is_none()).then_some(dir)
}

/// One finished subagent, as the harness saw it.
pub struct HelperRecord<'a> {
    pub agent_id: &'a str,
    /// The subagent type, such as `x100-judge`.
    pub subagent_type: &'a str,
    /// The session's own model, so a judge on the same model reads as a self-review.
    pub builder: &'a str,
    /// The model that ran.
    pub model: &'a str,
    /// The model the spawn asked for, when it named one.
    pub requested: Option<&'a str>,
    pub task: &'a str,
    pub status: &'a str,
    pub seconds: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(temp.path().join("src")).expect("src");
        fs::write(
            temp.path().join("src/a.mjs"),
            "export const add = (a, b) => a + b;\n",
        )
        .expect("a");
        fs::write(temp.path().join("README.md"), "# x\n").expect("readme");
        temp
    }

    #[test]
    fn a_shim_folder_that_cannot_go_on_path_whole_is_not_offered() {
        let temp = tempfile::tempdir().expect("tempdir");
        let shim = if cfg!(windows) { "100x.cmd" } else { "100x" };
        let bad = if cfg!(windows) { "a;b" } else { "a:b" };
        for (name, offered) in [(bad, false), ("plain", true)] {
            let global = temp.path().join(name);
            fs::create_dir_all(global.join("bin")).expect("bin");
            fs::write(global.join("bin").join(shim), "").expect("shim");
            assert_eq!(shim_dir_in(&global).is_some(), offered, "{name} on PATH");
        }
    }

    #[test]
    fn a_changed_code_file_with_no_rule_is_a_gap_and_docs_are_not() {
        let temp = project();
        let global = temp.path().join("global");
        let changed = vec!["src/a.mjs".to_owned(), "README.md".to_owned()];
        let gaps = proof_gaps(temp.path(), &global, &changed);
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!(gaps[0].starts_with("NO RULE src/a.mjs"));
        assert!(proof_gaps(temp.path(), &global, &["README.md".to_owned()]).is_empty());
        assert!(
            write_notice(temp.path(), &global, "src/a.mjs")
                .is_some_and(|text| text.contains("NO RULE"))
        );
        assert!(write_notice(temp.path(), &global, "README.md").is_none());
    }

    #[test]
    fn a_waiver_closes_the_gap_and_an_unproven_rule_opens_one() {
        let temp = project();
        let global = temp.path().join("global");
        let now = chrono::Utc::now();
        verify::waive(
            temp.path(),
            &["src/a.mjs".to_owned()],
            "glue with nothing to state",
            now,
        )
        .expect("waive");
        let changed = vec!["src/a.mjs".to_owned()];
        assert!(proof_gaps(temp.path(), &global, &changed).is_empty());
        assert_eq!(
            proof_summary(temp.path(), &global, &changed).as_deref(),
            Some("Proof: no rule holds, 1 waived.")
        );
        fs::write(temp.path().join("src/b.mjs"), "export const b = 1;\n").expect("b");
        verify::add_row(
            temp.path(),
            verify::NewRow {
                id: "b-is-one",
                kind: Some("invariant"),
                property: Some("b is always exactly one"),
                covers: Some("src/b.mjs"),
                command: Some("true"),
                level: Some("sampled"),
            },
            now,
        )
        .expect("add");
        let gaps = proof_gaps(temp.path(), &global, &["src/b.mjs".to_owned()]);
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!(
            gaps[0].contains("rule `b-is-one`") && gaps[0].contains("unchecked"),
            "{gaps:?}"
        );
    }

    #[test]
    fn one_holding_rule_reads_rule_holds() {
        let temp = project();
        let global = temp.path().join("global");
        let now = chrono::Utc::now();
        verify::add_row(
            temp.path(),
            verify::NewRow {
                id: "a-is-one",
                kind: Some("invariant"),
                property: Some("a is always exactly one"),
                covers: Some("src/a.mjs"),
                command: Some("true"),
                level: Some("exhaustive"),
            },
            now,
        )
        .expect("add");
        let mut row = verify::read_ledger(temp.path()).remove(0);
        assert!(
            verify::run_row(
                temp.path(),
                &mut row,
                std::time::Duration::from_secs(10),
                now
            )
            .expect("run")
            .ok
        );
        verify::write_ledger(temp.path(), std::slice::from_ref(&row)).expect("ledger");
        let red = verify::red_file(temp.path(), "a-is-one");
        std::fs::create_dir_all(red.parent().expect("red folder")).expect("red folder");
        std::fs::write(&red, "FAIL  a-is-one. typed by hand\n").expect("red");
        assert_eq!(
            proof_summary(temp.path(), &global, &["src/a.mjs".to_owned()]).as_deref(),
            Some("Proof: 1 rule holds (1 exhaustive).")
        );
    }

    #[test]
    fn paths_outside_the_ledger_root_have_no_relative_form() {
        let temp = project();
        let inside = temp.path().join("src/a.mjs");
        assert_eq!(
            relative_to(temp.path(), &inside).as_deref(),
            Some("src/a.mjs")
        );
        assert_eq!(
            relative_to(&temp.path().join("src"), &temp.path().join("README.md")),
            None
        );
        assert_eq!(
            ledger_root(&temp.path().join("src"), &temp.path().join("g")),
            temp.path().join("src")
        );
    }

    #[test]
    fn a_mockup_run_skips_the_proof_gate() {
        let temp = project();
        fs::write(temp.path().join("src/a.mjs"), "export const a = 1;\n").expect("write");
        let global = temp.path().join("global");
        assert!(!proof_gaps(temp.path(), &global, &["src/a.mjs".to_owned()]).is_empty());
        fs::create_dir_all(temp.path().join(".100x")).expect("dir");
        fs::write(temp.path().join(".100x/run.json"), r#"{"mode":"mockup"}"#).expect("run");
        assert!(proof_gaps(temp.path(), &global, &["src/a.mjs".to_owned()]).is_empty());
    }

    #[test]
    fn verification_off_has_no_gaps() {
        let temp = project();
        let global = temp.path().join("global");
        fs::create_dir_all(temp.path().join(".100x")).expect("dir");
        fs::write(
            temp.path().join(".100x/config.json"),
            "{\"verify\":{\"enabled\":false}}",
        )
        .expect("config");
        assert!(proof_gaps(temp.path(), &global, &["src/a.mjs".to_owned()]).is_empty());
    }

    #[test]
    fn an_open_run_names_its_next_step_until_it_is_finished() {
        let temp = project();
        let global = temp.path().join("global");
        assert!(open_run(temp.path(), &global).is_none());
        fs::create_dir_all(temp.path().join(".100x")).expect("dir");
        fs::write(
            temp.path().join(".100x/STATE.md"),
            "Stage: 2 build\nNext: the moment screen\n",
        )
        .expect("state");
        let run = open_run(&temp.path().join("src"), &global).expect("open");
        assert_eq!(run.next.as_deref(), Some("the moment screen"));
        assert!(
            continuation_reminder(&run, 1).contains("Next, from .100x/STATE.md: the moment screen")
        );
        fs::write(temp.path().join(".100x/finished.json"), "{}").expect("finished");
        assert!(open_run(temp.path(), &global).is_none());
        assert!(asks_the_owner("Which palette do you want?\n"));
        assert!(asks_the_owner("Which one? Tell me."));
        assert!(!asks_the_owner("Done."));
        assert!(!asks_the_owner("Which palette?\n\nDone."));
        assert!(!asks_the_owner("Run this:\n```\nwhich? none\n```\nDone."));
        assert!(asks_the_owner("```\ncode\n```\nWhich palette?"));
    }

    #[test]
    fn an_option_list_after_the_question_still_asks_the_owner() {
        assert!(asks_the_owner(
            "Which database should I use?\n\n1. Postgres\n2. SQLite"
        ));
        assert!(asks_the_owner(
            "Which database should I use?\n\n1. Postgres\n2. SQLite\n"
        ));
        assert!(asks_the_owner("Which one?\n\n- Postgres\n- SQLite"));
        assert!(asks_the_owner("Which one?\n\n1) Postgres\n2) SQLite"));
        assert!(asks_the_owner(
            "The schema is ready.\n\nWhich database should I use,\ngiven the size?\n\n1. Postgres\n2. SQLite"
        ));
        // A list with no question in it says nothing to the owner.
        assert!(!asks_the_owner("Pick one:\n\n1. Postgres\n2. SQLite"));
        // A list whose items ask the question does.
        assert!(asks_the_owner("- Postgres?\n- SQLite"));
        assert!(asks_the_owner("Pick one:\n\n- Postgres?\n- SQLite?"));
        assert!(asks_the_owner("1. Postgres?\n2. SQLite?"));
        // The last paragraph decides, even after an earlier question.
        assert!(!asks_the_owner("Which one?\n\n1. A\n\nDone."));
    }

    #[test]
    fn a_question_mark_inside_inline_code_does_not_ask_the_owner() {
        assert!(!asks_the_owner("Done:\n\n- propagate errors with `?`"));
        assert!(!asks_the_owner("Done:\n\n- fixed `a ? b : c`"));
        assert!(!asks_the_owner("Done: use `which?` in the log"));
        assert!(asks_the_owner("Done:\n\n- use `map` and `filter`?\n- skip"));
        assert!(asks_the_owner("Done:\n\n- `a?`\n- b?"));
    }

    #[test]
    fn a_question_mark_in_a_url_query_does_not_ask_the_owner() {
        assert!(!asks_the_owner("Preview: http://localhost:5173/?tab=1"));
        assert!(asks_the_owner("Preview ready. Open it?"));
        assert!(asks_the_owner("Preview ready (open it?)"));
    }

    #[test]
    fn helpers_are_recorded_only_in_a_project() {
        let temp = project();
        let entry = HelperRecord {
            agent_id: "a1",
            subagent_type: "x100-judge",
            builder: "subq-savant-1.4",
            model: "chatgpt/gpt-6.1-sol",
            requested: Some("chatgpt/gpt-6.1-sol"),
            task: "judge round 1",
            status: "finished",
            seconds: 3,
        };
        record_helper(temp.path(), &entry).expect("no project is fine");
        assert!(!temp.path().join(".100x/helpers.jsonl").exists());
        fs::create_dir_all(temp.path().join(".100x")).expect("dir");
        record_helper(temp.path(), &entry).expect("record");
        let text = fs::read_to_string(temp.path().join(".100x/helpers.jsonl")).expect("read");
        let value: Value = serde_json::from_str(text.trim()).expect("json");
        assert_eq!(value["model"], "chatgpt/gpt-6.1-sol");
        assert_eq!(value["source"], "distill");
        assert_eq!(value["type"], "x100-judge");
    }

    #[test]
    fn helpers_record_the_whole_task_text() {
        let temp = project();
        fs::create_dir_all(temp.path().join(".100x")).expect("dir");
        let task = format!(
            "Project folder. {} Question: is the judge on the model asked for?",
            "x".repeat(300)
        );
        let entry = HelperRecord {
            agent_id: "a1",
            subagent_type: "x100-judge",
            builder: "b",
            model: "m",
            requested: None,
            task: &task,
            status: "finished",
            seconds: 1,
        };
        record_helper(temp.path(), &entry).expect("record");
        let text = fs::read_to_string(temp.path().join(".100x/helpers.jsonl")).expect("read");
        let value: Value = serde_json::from_str(text.trim()).expect("json");
        assert_eq!(value["task"], task);
    }

    #[test]
    fn a_shim_that_cannot_be_moved_leaves_no_temporary_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("bin");
        let name = if cfg!(windows) { "100x.cmd" } else { "100x" };
        fs::create_dir_all(dir.join(name)).expect("blocking folder");
        fs::write(dir.join(name).join("keep"), "x").expect("keep");
        assert!(install_shim(temp.path(), Path::new("/opt/distill")).is_err());
        let temp_file = dir.join(format!(".{name}.{}", std::process::id()));
        assert!(!temp_file.exists(), "{} left behind", temp_file.display());
    }

    #[test]
    fn helpers_from_many_threads_leave_every_line_whole() {
        let temp = project();
        fs::create_dir_all(temp.path().join(".100x")).expect("dir");
        std::thread::scope(|scope| {
            for thread in 0..16 {
                let root = temp.path().to_path_buf();
                scope.spawn(move || {
                    for turn in 0..8 {
                        let agent = format!("a{thread}-{turn}");
                        let task = format!("agent {thread} turn {turn} {}", "x".repeat(400));
                        let entry = HelperRecord {
                            agent_id: &agent,
                            subagent_type: "x100-judge",
                            builder: "b",
                            model: "m",
                            requested: None,
                            task: &task,
                            status: "finished",
                            seconds: 1,
                        };
                        record_helper(&root, &entry).expect("record");
                    }
                });
            }
        });
        let text = fs::read_to_string(temp.path().join(".100x/helpers.jsonl")).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 16 * 8);
        for line in lines {
            serde_json::from_str::<Value>(line).expect("whole line");
        }
    }

    #[test]
    fn the_windows_shim_doubles_percent_signs_in_the_executable_path() {
        let (name, script) = shim_script(Path::new("C:\\Tools\\100%\\distill.exe"), true);
        assert_eq!(name, "100x.cmd");
        assert_eq!(
            script,
            b"@echo off\r\n\"C:\\Tools\\100%%\\distill.exe\" x100 %*\r\n".to_vec()
        );
    }

    #[test]
    fn a_receipt_is_sealed_and_names_the_model_that_ran() {
        let temp = tempfile::tempdir().expect("tempdir");
        let entry = HelperRecord {
            agent_id: "agent/1",
            subagent_type: "general-purpose",
            builder: "b",
            model: "m-ran",
            requested: Some("m-asked"),
            task: "t",
            status: "finished",
            seconds: 3,
        };
        let file = write_receipt(temp.path(), &entry, Some(10)).expect("receipt");
        assert!(file.ends_with("receipts/agent_1.json"));
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&file).expect("read")).expect("json");
        assert_eq!(value["ran"]["id"], "m-ran");
        assert_eq!(value["modelCheck"], "mismatch");
        assert_eq!(
            crate::seal::seal_state(temp.path(), &file),
            crate::seal::SealState::Ok
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_shim_keeps_unix_path_bytes_that_are_not_utf8() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let temp = tempfile::tempdir().expect("tempdir");
        let exe = PathBuf::from(std::ffi::OsString::from_vec(
            b"/opt/\xff\xfe/distill".to_vec(),
        ));
        let dir = install_shim(temp.path(), &exe).expect("shim");
        let script = fs::read(dir.join("100x")).expect("read");
        let needle = exe.as_os_str().as_bytes();
        assert!(
            script.windows(needle.len()).any(|window| window == needle),
            "the shim lost the executable path's raw bytes: {script:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_shim_runs_the_x100_subcommand_of_the_executable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = install_shim(temp.path(), Path::new("/opt/it's/distill")).expect("shim");
        let script = fs::read_to_string(dir.join("100x")).expect("read");
        assert_eq!(
            script,
            "#!/bin/sh\nexec '/opt/it'\\''s/distill' x100 \"$@\"\n"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(dir.join("100x"))
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }
}
