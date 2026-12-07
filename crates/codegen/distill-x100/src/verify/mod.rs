// Modified for Distill by Samuel Fajreldines, 2026.
//! The proof ledger, `verify/ledger.tsv` (upstream `lib/verify.mjs`, `100x verify`).
//!
//! `verify/ledger.tsv` holds what is claimed now, `verify/history.tsv` every
//! change appended, and `verify/red/<id>.txt` the failing run on a seeded
//! defect.

pub mod mutate;

mod drift;

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::tsv::{self, Row};
use crate::verify::mutate::tokenizer::js_space;
use crate::{CmdResult, Ctx, Fail};

pub const KINDS: &[&str] = &[
    "state",
    "transition",
    "precondition",
    "postcondition",
    "invariant",
    "liveness",
];
pub const LEVELS: &[&str] = &["exhaustive", "bounded", "sampled"];
pub const LEDGER_COLUMNS: &[&str] = &[
    "id",
    "kind",
    "property",
    "covers",
    "covers_hash",
    "command",
    "level",
    "red",
    "status",
    "checked_at",
    "commit",
    "ran_hash",
];
pub const HISTORY_COLUMNS: &[&str] = &["ts", "id", "event", "commit", "hash", "note", "result"];
pub const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".100x",
    "dist",
    "build",
    "coverage",
    ".next",
    "vendor",
];
pub const RED_MAGIC: &str = "# made by 100x verify mutate";

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]*$").unwrap());
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\.(?:mjs|cjs|js|jsx|ts|tsx|py|go|rs|java|kt|swift|rb|c|cc|cpp|h|hpp|cs|php|lua|gd|scala|ex|exs|clj|dart|zig)$")
        .unwrap()
});
pub(crate) static TEST_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|/)(?:tests?|__tests__|spec|specs|e2e|fixtures)/|\.(?:test|spec)\.[a-z]+$|(?:^|/)[^/]*\.config\.[a-z]+$",
    )
    .unwrap()
});
// JavaScript's `^` in multiline mode also follows a lone `\r`, U+2028 and U+2029.
static FAIL_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\r\n\u{2028}\u{2029}])FAIL\s+\S").unwrap());
static BOUNDED_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\r\n\u{2028}\u{2029}])BOUNDED(?-u:\b)").unwrap());
static WAIVED_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-zA-Z0-9]+").unwrap());
static TRAILING_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-\d+$").unwrap());

/// The state of one ledger row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    Holds,
    Stale,
    Broken,
    Unproven,
    Unchecked,
    Waived,
}

impl RowState {
    /// The upstream word for the state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Holds => "holds",
            Self::Stale => "stale",
            Self::Broken => "broken",
            Self::Unproven => "unproven",
            Self::Unchecked => "unchecked",
            Self::Waived => "waived",
        }
    }
}

/// Which red run proved a row: one the tool made, or one typed by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedBy {
    Tool,
    Hand,
}

impl RedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Hand => "hand",
        }
    }
}

/// A `verify/red/<id>.txt` read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedRun {
    pub by: RedBy,
    pub command: Option<String>,
    pub defect: Option<String>,
    pub exit: Option<String>,
    pub digest: Option<String>,
    pub body: String,
    pub intact: bool,
    pub broken: Option<String>,
}

impl RedRun {
    fn hand(body: String) -> Self {
        Self {
            by: RedBy::Hand,
            command: None,
            defect: None,
            exit: None,
            digest: None,
            body,
            intact: false,
            broken: None,
        }
    }
}

/// What a run of a row's command means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub ok: bool,
    pub note: String,
}

/// A run of a row's command: its verdict, note and combined output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub ok: bool,
    pub note: String,
    pub output: String,
}

/// What `100x finish` asks of the ledger: nothing, any row, or a property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Required {
    #[default]
    Off,
    Any,
    Properties,
}

/// Problems and warnings `100x finish` reports about the ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerCheck {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// The fields `100x verify add` writes for a new row.
#[derive(Debug, Clone, Default)]
pub struct NewRow<'a> {
    pub id: &'a str,
    pub kind: Option<&'a str>,
    pub property: Option<&'a str>,
    pub covers: Option<&'a str>,
    pub command: Option<&'a str>,
    pub level: Option<&'a str>,
}

/// The fields `100x verify amend` changes; `None` leaves a field alone.
#[derive(Debug, Clone, Default)]
pub struct Amend<'a> {
    pub property: Option<&'a str>,
    pub covers: Option<&'a str>,
    pub command: Option<&'a str>,
    pub level: Option<&'a str>,
}

pub fn ledger_dir(root: &Path) -> PathBuf {
    root.join("verify")
}

pub fn ledger_file(root: &Path) -> PathBuf {
    ledger_dir(root).join("ledger.tsv")
}

pub fn history_file(root: &Path) -> PathBuf {
    ledger_dir(root).join("history.tsv")
}

pub fn red_file(root: &Path, id: &str) -> PathBuf {
    ledger_dir(root).join("red").join(format!("{id}.txt"))
}

pub fn mutation_file(root: &Path, id: &str) -> PathBuf {
    ledger_dir(root).join("mutation").join(format!("{id}.txt"))
}

fn short(hash: &str) -> String {
    hash.chars().take(16).collect()
}

/// `path.relative` as Node writes it: a path outside the project is named with
/// `..`, and a path inside it is relative. A lexically different root (another
/// drive) keeps the absolute path, as Node does.
fn relative(root: &Path, file: &Path) -> String {
    let root = normalize(root);
    let file = normalize(file);
    let root_parts: Vec<Component> = root.components().collect();
    let file_parts: Vec<Component> = file.components().collect();
    if root_parts.first() != file_parts.first() {
        return file.to_string_lossy().replace('\\', "/");
    }
    let common = root_parts
        .iter()
        .zip(&file_parts)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts: Vec<String> = Vec::new();
    for _ in common..root_parts.len() {
        parts.push("..".to_owned());
    }
    for part in &file_parts[common..] {
        parts.push(part.as_os_str().to_string_lossy().into_owned());
    }
    parts.join("/")
}

fn parse_rows(text: &str, columns: &[&str]) -> Vec<Row> {
    text.split('\n')
        .filter(|line| !line.is_empty())
        .skip(1)
        .map(|line| {
            let cells: Vec<&str> = line.split('\t').collect();
            columns
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    (
                        (*name).to_owned(),
                        cells.get(index).copied().unwrap_or("").to_owned(),
                    )
                })
                .collect()
        })
        .collect()
}

/// A tab file's rows, decoded the way upstream `readFileSync(file, 'utf8')`
/// does: invalid bytes become U+FFFD instead of emptying the file. A file that
/// exists but cannot be read is an error; a missing one has no rows. Upstream
/// `existsSync` is false when any part of the path is not a folder, so a
/// regular file named `verify` also reads as no rows rather than an error.
fn read_rows(path: &Path, columns: &[&str]) -> Result<Vec<Row>, Fail> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    match fs::read(path) {
        Ok(bytes) => Ok(parse_rows(&String::from_utf8_lossy(&bytes), columns)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(Fail::new(format!(
            "{} could not be read: {error}",
            path.display()
        ))),
    }
}

pub(crate) fn read_ledger_checked(root: &Path) -> Result<Vec<Row>, Fail> {
    read_rows(&ledger_file(root), LEDGER_COLUMNS)
}

pub fn read_ledger(root: &Path) -> Vec<Row> {
    read_ledger_checked(root).unwrap_or_default()
}

pub fn read_history(root: &Path) -> Vec<Row> {
    read_rows(&history_file(root), HISTORY_COLUMNS).unwrap_or_default()
}

pub fn write_ledger(root: &Path, rows: &[Row]) -> Result<(), crate::Fail> {
    tsv::write(&ledger_file(root), LEDGER_COLUMNS, rows)
}

pub fn append_history(root: &Path, fields: &Row, now: DateTime<Utc>) -> Result<(), crate::Fail> {
    let mut row = Row::new();
    row.insert("ts".to_owned(), tsv::timestamp(now));
    for key in ["id", "event", "commit", "hash", "note", "result"] {
        row.insert(key.to_owned(), fields.get(key).cloned().unwrap_or_default());
    }
    tsv::append(&history_file(root), HISTORY_COLUMNS, &row).map(|_| ())
}

pub fn split_covers(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .map(|part| part.strip_prefix("./").unwrap_or(part))
        .map(|part| part.trim_end_matches('/'))
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `path.join(root, entry)` as Node writes it: a leading slash does not
/// replace the project, it names a path inside it.
pub(crate) fn inside(root: &Path, entry: &str) -> PathBuf {
    #[cfg(windows)]
    let entry = entry.trim_start_matches(['/', '\\']);
    #[cfg(not(windows))]
    let entry = entry.trim_start_matches('/');
    root.join(entry)
}

/// Walks `entry` below `root`, pushing each file's relative path. A link is not
/// followed; it only counts as present when its target exists.
pub(crate) fn walk(root: &Path, entry: &str, out: &mut Vec<String>) -> bool {
    walk_checked(root, entry, out).unwrap_or(false)
}

/// `walk`, but a folder it cannot read is an error naming that folder.
pub(crate) fn walk_checked(root: &Path, entry: &str, out: &mut Vec<String>) -> Result<bool, Fail> {
    let full = inside(root, entry);
    let Ok(stat) = fs::symlink_metadata(&full) else {
        return Ok(false);
    };
    if stat.file_type().is_symlink() {
        return Ok(full.exists());
    }
    if stat.is_file() {
        out.push(entry.to_owned());
        return Ok(true);
    }
    if !stat.is_dir() {
        return Ok(false);
    }
    let mut names: Vec<String> = fs::read_dir(&full)
        .map_err(|error| Fail::new(format!("Could not read {}: {error}", full.display())))?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        if SKIP_DIRS.contains(&name.as_str()) || name.starts_with('.') {
            continue;
        }
        walk_checked(root, &format!("{entry}/{name}"), out)?;
    }
    Ok(true)
}

#[derive(Debug, Default)]
struct Covers {
    hash: String,
    #[allow(
        dead_code,
        reason = "upstream returns the count, and the tests read it"
    )]
    files: usize,
    missing: Vec<String>,
}

fn covers_hash(root: &Path, covers: &[String]) -> Result<Covers, Fail> {
    let mut files = Vec::new();
    let mut missing = Vec::new();
    for entry in covers {
        if !walk_checked(root, entry, &mut files)? {
            missing.push(entry.clone());
        }
    }
    let count = files.len();
    // Upstream sorts the names with `Array.prototype.sort`, which compares
    // UTF-16 code units, before hashing them in order.
    let mut unique: Vec<&String> = files.iter().collect();
    unique.sort_by(|left, right| utf16_cmp(left, right));
    unique.dedup();
    let mut hasher = Sha256::new();
    for file in unique {
        hasher.update(file.as_bytes());
        hasher.update([0]);
        let path = inside(root, file);
        let bytes = fs::read(&path)
            .map_err(|error| Fail::new(format!("Could not read {}: {error}", path.display())))?;
        hasher.update(&bytes);
        hasher.update([0]);
    }
    Ok(Covers {
        hash: short(&format!("{:x}", hasher.finalize())),
        files: count,
        missing,
    })
}

/// Orders two strings by UTF-16 code units, as JavaScript's `<` does.
fn utf16_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

pub fn hash_covers(root: &Path, covers: &[String]) -> Result<String, Fail> {
    Ok(covers_hash(root, covers)?.hash)
}

pub fn body_digest(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    short(&format!("{:x}", hasher.finalize()))
}

fn one_line(text: &str) -> String {
    text.split(js_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A sentence length as upstream measures it: `String.length` counts UTF-16
/// code units, so an astral character counts twice.
fn text_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn red_run(command: &str, defect: &str, exit: Option<i32>, body: &str) -> String {
    let text = body.replace("\r\n", "\n");
    format!(
        "{RED_MAGIC}\n# command: {}\n# defect: {}\n# exit: {}\n# digest: {}\n{text}",
        one_line(command),
        one_line(defect),
        one_line(&exit.map(|code| code.to_string()).unwrap_or_default()),
        body_digest(&text),
    )
}

pub fn read_red_run(raw: &str) -> RedRun {
    let text = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.first().copied() != Some(RED_MAGIC) {
        return RedRun::hand(text);
    }
    let field = |index: usize, name: &str| -> Option<String> {
        let prefix = format!("# {name}: ");
        lines
            .get(index)
            .and_then(|line| line.strip_prefix(&prefix))
            .map(str::to_owned)
    };
    let command = field(1, "command");
    let defect = field(2, "defect");
    let exit = field(3, "exit");
    let digest = field(4, "digest");
    if command.is_none() || defect.is_none() || exit.is_none() || digest.is_none() {
        return RedRun {
            by: RedBy::Tool,
            command,
            defect,
            exit,
            digest,
            body: String::new(),
            intact: false,
            broken: Some("its header is cut short".to_owned()),
        };
    }
    let body = lines[5..].join("\n");
    let intact = body_digest(&body) == digest.as_deref().unwrap_or_default();
    RedRun {
        by: RedBy::Tool,
        command,
        defect,
        exit,
        digest,
        body,
        intact,
        broken: None,
    }
}

/// Whether a failing run on file shows this row's check failing. A run the
/// tool made must be for this row's command and unedited; one typed by hand is
/// accepted and named as such.
pub fn red_proof(
    root: &Path,
    id: &str,
    named: Option<&str>,
    command: Option<&str>,
) -> Result<RedBy, String> {
    let named = named.filter(|name| {
        !name.is_empty()
            && !Path::new(name).is_absolute()
            && !Path::new(name).has_root()
            && !name.split('/').any(|p| p == "..")
    });
    let file = match named {
        Some(name) => root.join(name),
        None => red_file(root, id),
    };
    let name = relative(root, &file);
    if !file.exists() {
        return Err(format!(
            "no failing run in {name}. Run 100x verify mutate {id} to plant defects and keep the first one the check catches, or seed one defect in a throwaway copy of the covered code, run the check, and save the failing output there"
        ));
    }
    // Upstream reads the file with `readFileSync(file, 'utf8')`: invalid bytes
    // become U+FFFD instead of making the run look absent.
    let Ok(config) = fs::read(&file) else {
        return Err(format!(
            "no failing run in {name}. Run 100x verify mutate {id} to plant defects and keep the first one the check catches, or seed one defect in a throwaway copy of the covered code, run the check, and save the failing output there"
        ));
    };
    let raw = String::from_utf8_lossy(&config);
    let made = read_red_run(&raw);
    if made.by == RedBy::Tool {
        let again = format!("Run 100x verify mutate {id} again");
        if let Some(broken) = &made.broken {
            return Err(format!(
                "{name} says 100x verify mutate made it, and {broken}. {again}"
            ));
        }
        if let Some(command) = command
            && made.command.as_deref() != Some(one_line(command).as_str())
        {
            return Err(format!(
                "{name} was made for another command ({}), so it does not show this check failing. {again}",
                made.command.as_deref().unwrap_or_default()
            ));
        }
        if !made.intact {
            return Err(format!(
                "{name} was changed after 100x verify mutate wrote it, so its digest does not match. {again}"
            ));
        }
        if !FAIL_LINE.is_match(&made.body) {
            return Err(format!(
                "{name} has no FAIL line, so it does not show the check failing"
            ));
        }
        return Ok(RedBy::Tool);
    }
    if !FAIL_LINE.is_match(&made.body) {
        return Err(format!(
            "{name} has no FAIL line, so it does not show the check failing"
        ));
    }
    Ok(RedBy::Hand)
}

fn cell<'a>(row: &'a Row, key: &str) -> &'a str {
    row.get(key).map_or("", String::as_str)
}

fn row_state_full(root: &Path, row: &Row) -> Result<(RowState, String, Option<RedBy>), Fail> {
    if cell(row, "kind") == "waived" {
        return Ok((RowState::Waived, cell(row, "property").to_owned(), None));
    }
    let now = covers_hash(root, &split_covers(cell(row, "covers")))?;
    if cell(row, "status") == "broken" {
        return Ok((
            RowState::Broken,
            format!("the last run failed at {}", cell(row, "commit")),
            None,
        ));
    }
    if !now.missing.is_empty() {
        return Ok((
            RowState::Stale,
            format!("covered path is gone: {}", now.missing.join(", ")),
            None,
        ));
    }
    if now.hash != cell(row, "covers_hash") {
        return Ok((
            RowState::Stale,
            "the covered code changed after the last sync. Read what changed, run the check, then sync"
                .to_owned(),
            None,
        ));
    }
    if cell(row, "status") != "holds" {
        return Ok((RowState::Unchecked, "never run".to_owned(), None));
    }
    let proof = red_proof(
        root,
        cell(row, "id"),
        Some(cell(row, "red")),
        Some(cell(row, "command")),
    );
    Ok(match proof {
        Ok(by) => (RowState::Holds, String::new(), Some(by)),
        Err(why) => (RowState::Unproven, why, None),
    })
}

pub fn row_state(root: &Path, row: &Row) -> Result<RowState, Fail> {
    Ok(row_state_full(root, row)?.0)
}

fn check_row(root: &Path, row: &Row) -> Vec<String> {
    let mut errors = Vec::new();
    if !ID.is_match(cell(row, "id")) {
        errors.push("id must be lowercase words joined by hyphens".to_owned());
    }
    if !KINDS.contains(&cell(row, "kind")) {
        errors.push(format!("kind must be one of {}", KINDS.join(", ")));
    }
    if text_len(cell(row, "property").trim()) < 12 {
        errors.push("property must be one plain sentence that says what always holds".to_owned());
    }
    if !LEVELS.contains(&cell(row, "level")) {
        errors.push(format!(
            "level must be one of {}. Say what the check really does: exhaustive visits every state of the model, bounded stopped at a limit, sampled is random cases",
            LEVELS.join(", ")
        ));
    }
    if cell(row, "command").trim().is_empty() {
        errors.push(
            "command is missing. It runs from the project root and exits 0 when the property holds"
                .to_owned(),
        );
    }
    let covers = split_covers(cell(row, "covers"));
    if covers.is_empty() {
        errors.push(
            "covers is missing. List the files or folders whose code the property is about"
                .to_owned(),
        );
    }
    let gone: Vec<&String> = covers
        .iter()
        .filter(|entry| !inside(root, entry).exists())
        .collect();
    if !gone.is_empty() {
        let names: Vec<&str> = gone.iter().map(|entry| entry.as_str()).collect();
        errors.push(format!(
            "covers names paths that do not exist: {}",
            names.join(", ")
        ));
    }
    if covers.iter().any(|entry| {
        Path::new(entry).is_absolute()
            || Path::new(entry).has_root()
            || entry.split('/').any(|part| part == "..")
    }) {
        errors.push("covers must stay inside the project".to_owned());
    }
    errors
}

fn join_errors(errors: Vec<String>) -> Fail {
    Fail::new(format!("{}.", errors.join(". ")))
}

pub fn add_row(root: &Path, fields: NewRow<'_>, now: DateTime<Utc>) -> Result<Row, Fail> {
    let rows = read_ledger_checked(root)?;
    let mut row = Row::new();
    let property = fields.property.unwrap_or_default().trim();
    let covers = split_covers(fields.covers.unwrap_or_default()).join(",");
    row.insert("id".to_owned(), fields.id.to_owned());
    row.insert(
        "kind".to_owned(),
        fields.kind.unwrap_or_default().to_owned(),
    );
    row.insert("property".to_owned(), property.to_owned());
    row.insert("covers".to_owned(), covers);
    row.insert(
        "command".to_owned(),
        fields.command.unwrap_or_default().trim().to_owned(),
    );
    row.insert(
        "level".to_owned(),
        fields.level.unwrap_or_default().to_owned(),
    );
    row.insert("red".to_owned(), format!("verify/red/{}.txt", fields.id));
    row.insert("status".to_owned(), "unchecked".to_owned());
    row.insert("checked_at".to_owned(), String::new());
    row.insert("commit".to_owned(), String::new());
    row.insert("ran_hash".to_owned(), String::new());
    let mut errors = check_row(root, &row);
    let id = fields.id;
    if rows.iter().any(|existing| cell(existing, "id") == id) {
        errors.push(format!(
            "the id {id} is already in the ledger. Amend it, or pick another id"
        ));
    }
    if !errors.is_empty() {
        return Err(join_errors(errors));
    }
    let hash = covers_hash(root, &split_covers(cell(&row, "covers")))?.hash;
    row.insert("covers_hash".to_owned(), hash.clone());
    let mut rows = rows;
    rows.push(row.clone());
    write_ledger(root, &rows)?;
    let mut history = Row::new();
    history.insert("id".to_owned(), id.to_owned());
    history.insert("event".to_owned(), "add".to_owned());
    history.insert("commit".to_owned(), crate::git::head_short(root));
    history.insert("hash".to_owned(), hash);
    history.insert("note".to_owned(), property.to_owned());
    history.insert("result".to_owned(), "unchecked".to_owned());
    append_history(root, &history, now)?;
    Ok(row)
}

pub fn waive(
    root: &Path,
    paths: &[String],
    why: &str,
    now: DateTime<Utc>,
) -> Result<Vec<String>, Fail> {
    let mut rows = read_ledger_checked(root)?;
    let reason = why.trim();
    if text_len(reason) < 12 {
        return Err(join_errors(vec![
            "--why must say, in a sentence, why no property can be written for this code"
                .to_owned(),
        ]));
    }
    let mut added = Vec::new();
    let entries: Vec<String> = paths.iter().flat_map(|path| split_covers(path)).collect();
    for entry in entries {
        if !root.join(&entry).exists() {
            return Err(join_errors(vec![format!("no such path: {entry}")]));
        }
        let mut id = format!(
            "waived-{}",
            WAIVED_ID
                .replace_all(&entry, "-")
                .to_lowercase()
                .trim_matches('-')
        );
        if rows
            .iter()
            .any(|row| cell(row, "id") == id && cell(row, "covers") == entry)
        {
            continue;
        }
        let mut n = 2;
        while rows.iter().any(|row| cell(row, "id") == id) {
            id = format!("{}-{n}", TRAILING_NUMBER.replace(&id, ""));
            n += 1;
        }
        let hash = hash_covers(root, std::slice::from_ref(&entry))?;
        let mut row = Row::new();
        row.insert("id".to_owned(), id.clone());
        row.insert("kind".to_owned(), "waived".to_owned());
        row.insert("property".to_owned(), reason.to_owned());
        row.insert("covers".to_owned(), entry);
        row.insert("covers_hash".to_owned(), hash);
        row.insert("command".to_owned(), String::new());
        row.insert("level".to_owned(), String::new());
        row.insert("red".to_owned(), String::new());
        row.insert("status".to_owned(), "waived".to_owned());
        row.insert("checked_at".to_owned(), tsv::timestamp(now));
        row.insert("commit".to_owned(), crate::git::head_short(root));
        row.insert("ran_hash".to_owned(), String::new());
        rows.push(row);
        let mut history = Row::new();
        history.insert("id".to_owned(), id.clone());
        history.insert("event".to_owned(), "waive".to_owned());
        history.insert("commit".to_owned(), crate::git::head_short(root));
        history.insert("hash".to_owned(), String::new());
        history.insert("note".to_owned(), reason.to_owned());
        history.insert("result".to_owned(), "waived".to_owned());
        append_history(root, &history, now)?;
        added.push(id);
    }
    write_ledger(root, &rows)?;
    Ok(added)
}

pub fn verdict_of(
    row: &Row,
    status: Option<i32>,
    timed_out: bool,
    seconds: f64,
    output: &str,
) -> Verdict {
    let mut ok = status == Some(0) && !timed_out;
    let mut note = if ok {
        "exit 0".to_owned()
    } else if timed_out {
        format!("timed out after {} s", seconds.round())
    } else {
        match status {
            Some(status) => format!("exit {status}"),
            None => "exit null".to_owned(),
        }
    };
    if ok && cell(row, "level") == "exhaustive" && BOUNDED_LINE.is_match(output) {
        ok = false;
        note = "the ledger says exhaustive but the checker reported BOUNDED. Raise its limits, or change the level to bounded".to_owned();
    }
    if ok && FAIL_LINE.is_match(output) {
        ok = false;
        note = "exit 0 but the output has a FAIL line".to_owned();
    }
    Verdict { ok, note }
}

/// What one command run found, from `run_row` or a mutant's check (upstream
/// `spawnSync` in `runRow` and `runCommand` in `lib/mutate.mjs`).
pub(crate) struct Ran {
    pub(crate) status: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) output: String,
    pub(crate) seconds: f64,
}

/// How the two pipes are collected. Upstream `runCommand` reads a mutant's
/// output as it arrives into one buffer; `spawnSync` in `runRow` keeps stdout
/// and stderr apart, and `runRow` prints stdout first.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capture {
    Streamed,
    Split,
}

const OUTPUT_CAP: usize = 8_000_000;
const OUTPUT_KEEP: usize = 4_000_000;
const ROW_OUTPUT_CAP: usize = 64 * 1024 * 1024;

fn take_output(shared: &Mutex<Vec<u8>>, chunk: &[u8]) {
    if let Ok(mut bytes) = shared.lock() {
        bytes.extend_from_slice(chunk);
        if bytes.len() > OUTPUT_CAP {
            let cut = bytes.len() - OUTPUT_KEEP;
            bytes.drain(..cut);
        }
    }
}

/// Keeps the head: `spawnSync` reports an overflow but keeps what it collected
/// from the start, and an early `FAIL` line is where the reason is.
fn take_head(shared: &Mutex<Vec<u8>>, chunk: &[u8], cap: usize) -> bool {
    if let Ok(mut bytes) = shared.lock() {
        let room = cap.saturating_sub(bytes.len());
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
        chunk.len() > room
    } else {
        false
    }
}

fn read_pipe(
    mut stream: impl Read,
    shared: Arc<Mutex<Vec<u8>>>,
    capture: Capture,
    cap: usize,
    overflow: Option<Arc<AtomicBool>>,
) {
    let mut buffer = [0_u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let over = match capture {
                    Capture::Streamed => {
                        take_output(&shared, &buffer[..count]);
                        false
                    }
                    Capture::Split => take_head(&shared, &buffer[..count], cap),
                };
                if over {
                    if let Some(flag) = &overflow {
                        flag.store(true, Ordering::SeqCst);
                    }
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "the child and its process group are waited on, or killed on timeout, before the function returns"
)]
fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/pid", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Runs `command` with the shell in `cwd`, in its own process group, and reads
/// both pipes as they arrive (upstream `runCommand` for a mutant's check).
#[allow(
    clippy::disallowed_methods,
    reason = "the child and its process group are waited on, or killed on timeout, before the function returns"
)]
pub(crate) fn run_command(cwd: &Path, command: &str, timeout: Duration) -> Result<Ran, Fail> {
    run_command_with(cwd, command, timeout, Capture::Streamed)
}

/// Runs `command`, keeping `capture`'s buffers. The deadline covers the pipes:
/// a background process that keeps stdout open is killed with the group, and
/// the run counts as a timeout (upstream `runRow`, `spawnSync`).
#[allow(
    clippy::disallowed_methods,
    reason = "the child and its process group are waited on, or killed on timeout, before the function returns"
)]
pub(crate) fn run_command_with(
    cwd: &Path,
    command: &str,
    timeout: Duration,
    capture: Capture,
) -> Result<Ran, Fail> {
    run_command_with_cap(cwd, command, timeout, capture, ROW_OUTPUT_CAP)
}

#[allow(
    clippy::disallowed_methods,
    reason = "the child and its process group are waited on, or killed on timeout or when its output overflows, before the function returns"
)]
fn run_command_with_cap(
    cwd: &Path,
    command: &str,
    timeout: Duration,
    capture: Capture,
    cap: usize,
) -> Result<Ran, Fail> {
    let started = Instant::now();
    let mut process = if cfg!(windows) {
        // `cmd` reads its own command line, so quotes inside the command have
        // to reach it verbatim, as Node passes them to `cmd /d /s /c "<cmd>"`.
        let mut process = Command::new("cmd");
        process.arg("/d").arg("/s").arg("/c");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            process.raw_arg(format!("\"{command}\""));
        }
        process
    } else {
        let mut process = Command::new("sh");
        process.arg("-c").arg(command);
        process
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    let mut child = process
        .current_dir(cwd)
        .env_remove("NODE_TEST_CONTEXT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let guard = crate::signals::on_interrupt(move || kill_group(pid));
    let shared = Arc::new(Mutex::new(Vec::new()));
    let overflow = (capture == Capture::Split).then(|| Arc::new(AtomicBool::new(false)));
    let errors = (capture == Capture::Split).then(|| Arc::new(Mutex::new(Vec::new())));
    let out_buffer = Arc::clone(&shared);
    let err_buffer = errors
        .as_ref()
        .map_or_else(|| Arc::clone(&shared), Arc::clone);
    let out_overflow = overflow.clone();
    let out_reader = child.stdout.take().map(|stream| {
        let shared = Arc::clone(&out_buffer);
        std::thread::spawn(move || read_pipe(stream, shared, capture, cap, out_overflow))
    });
    let err_overflow = overflow.clone();
    let err_reader = child.stderr.take().map(|stream| {
        let shared = Arc::clone(&err_buffer);
        std::thread::spawn(move || read_pipe(stream, shared, capture, cap, err_overflow))
    });
    let pipes_done = || {
        out_reader
            .as_ref()
            .is_none_or(|reader| reader.is_finished())
            && err_reader
                .as_ref()
                .is_none_or(|reader| reader.is_finished())
    };
    let mut timed_out = false;
    let mut overflowed = false;
    let status = loop {
        if overflow
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            kill_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            overflowed = true;
            break None;
        }
        let exited = child.try_wait()?;
        if exited.is_some() && pipes_done() {
            break exited;
        }
        if started.elapsed() >= timeout {
            kill_group(pid);
            let _ = child.kill();
            let status = child.wait().ok();
            timed_out = true;
            break status;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // A descendant that left the group keeps the pipe open, so after a timeout
    // the readers are left to finish on their own and the run returns what it
    // has read; `spawnSync` closes its pipes at the deadline too.
    if !timed_out && !overflowed {
        for reader in [out_reader, err_reader].into_iter().flatten() {
            let _ = reader.join();
        }
    }
    // A reader can set the flag just after the loop's last look and still
    // finish, so the pipes are checked again before the result is built.
    if overflow
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::SeqCst))
    {
        overflowed = true;
    }
    drop(guard);
    let mut bytes = shared.lock().map(|bytes| bytes.clone()).unwrap_or_default();
    if let Some(errors) = &errors
        && let Ok(tail) = errors.lock()
    {
        bytes.extend_from_slice(&tail);
    }
    Ok(Ran {
        status: if overflowed {
            None
        } else {
            status.and_then(|status| status.code())
        },
        timed_out,
        output: String::from_utf8_lossy(&bytes).into_owned(),
        seconds: started.elapsed().as_secs_f64(),
    })
}

pub fn run_row(
    root: &Path,
    row: &mut Row,
    timeout: Duration,
    now: DateTime<Utc>,
) -> Result<RunResult, Fail> {
    let command = cell(row, "command").to_owned();
    if command.trim().is_empty() {
        let id = cell(row, "id").to_owned();
        return Err(Fail::new(format!(
            "the command for {id} is blank, so there is nothing to run. Set one with 100x verify amend {id} --command \"<cmd>\""
        )));
    }
    let ran = run_command_with(root, &command, timeout, Capture::Split)?;
    let verdict = verdict_of(
        row,
        ran.status,
        ran.timed_out,
        timeout.as_secs_f64(),
        &ran.output,
    );
    let elapsed = (ran.seconds * 10.0).round() / 10.0;
    row.insert(
        "status".to_owned(),
        if verdict.ok { "holds" } else { "broken" }.to_owned(),
    );
    row.insert("checked_at".to_owned(), tsv::timestamp(now));
    row.insert("commit".to_owned(), crate::git::head_short(root));
    let ran_hash = hash_covers(root, &split_covers(cell(row, "covers")))?;
    row.insert("ran_hash".to_owned(), ran_hash.clone());
    let mut history = Row::new();
    history.insert("id".to_owned(), cell(row, "id").to_owned());
    history.insert("event".to_owned(), "run".to_owned());
    history.insert("commit".to_owned(), cell(row, "commit").to_owned());
    history.insert("hash".to_owned(), ran_hash);
    history.insert(
        "note".to_owned(),
        format!("{}, {} s", verdict.note, elapsed),
    );
    history.insert(
        "result".to_owned(),
        if verdict.ok { "holds" } else { "broken" }.to_owned(),
    );
    append_history(root, &history, now)?;
    Ok(RunResult {
        ok: verdict.ok,
        note: verdict.note,
        output: ran.output,
    })
}

pub fn sync_row(root: &Path, row: &mut Row, note: &str, now: DateTime<Utc>) -> Result<(), Fail> {
    let said = note.trim();
    if text_len(said) < 12 {
        return Err(join_errors(vec![
            "--note must say what you read and why the property still describes the code"
                .to_owned(),
        ]));
    }
    if cell(row, "kind") == "waived" {
        return Err(join_errors(vec!["a waiver has nothing to sync".to_owned()]));
    }
    if cell(row, "status") != "holds" {
        return Err(join_errors(vec![format!(
            "the last run of {} is {}. Run it and get green before moving the sync forward",
            cell(row, "id"),
            cell(row, "status")
        )]));
    }
    let hash = covers_hash(root, &split_covers(cell(row, "covers")))?;
    if !hash.missing.is_empty() {
        return Err(join_errors(vec![format!(
            "covered path is gone: {}. Amend the covers first",
            hash.missing.join(", ")
        )]));
    }
    if cell(row, "ran_hash") != hash.hash {
        return Err(join_errors(vec![format!(
            "the covered code changed after the last green run of {}. Run it again on the code as it is now, then sync",
            cell(row, "id")
        )]));
    }
    row.insert("covers_hash".to_owned(), hash.hash.clone());
    let mut history = Row::new();
    history.insert("id".to_owned(), cell(row, "id").to_owned());
    history.insert("event".to_owned(), "sync".to_owned());
    history.insert("commit".to_owned(), crate::git::head_short(root));
    history.insert("hash".to_owned(), hash.hash);
    history.insert("note".to_owned(), said.to_owned());
    history.insert("result".to_owned(), "holds".to_owned());
    append_history(root, &history, now)?;
    Ok(())
}

pub fn amend_row(
    root: &Path,
    row: &mut Row,
    changes: Amend<'_>,
    evidence: &str,
    now: DateTime<Utc>,
) -> Result<(), Fail> {
    let said = evidence.trim();
    if text_len(said) < 12 {
        return Err(join_errors(vec![
            "--evidence must cite why the promise changed on purpose: a commit, a test, a doc line"
                .to_owned(),
        ]));
    }
    let before = serde_json::json!({
        "property": cell(row, "property"),
        "covers": cell(row, "covers"),
        "command": cell(row, "command"),
        "level": cell(row, "level"),
    });
    let mut next = row.clone();
    for (key, value) in [
        ("property", changes.property),
        ("covers", changes.covers),
        ("command", changes.command),
        ("level", changes.level),
    ] {
        if let Some(value) = value {
            next.insert(key.to_owned(), value.to_owned());
        }
    }
    next.insert(
        "covers".to_owned(),
        split_covers(cell(&next, "covers")).join(","),
    );
    let errors = check_row(root, &next);
    if !errors.is_empty() {
        return Err(join_errors(errors));
    }
    let hash = covers_hash(root, &split_covers(cell(&next, "covers")))?.hash;
    next.insert("covers_hash".to_owned(), hash.clone());
    next.insert("status".to_owned(), "unchecked".to_owned());
    *row = next;
    let mut history = Row::new();
    history.insert("id".to_owned(), cell(row, "id").to_owned());
    history.insert("event".to_owned(), "amend".to_owned());
    history.insert("commit".to_owned(), crate::git::head_short(root));
    history.insert("hash".to_owned(), hash);
    history.insert("note".to_owned(), format!("was {before} evidence: {said}"));
    history.insert("result".to_owned(), "unchecked".to_owned());
    append_history(root, &history, now)?;
    Ok(())
}

pub fn retire_row(
    root: &Path,
    id: Option<&str>,
    why: &str,
    now: DateTime<Utc>,
) -> Result<(), Fail> {
    let said = why.trim();
    if text_len(said) < 12 {
        return Err(join_errors(vec![
            "--why must say why this property no longer applies".to_owned(),
        ]));
    }
    // Upstream compares the id against JS undefined, which matches no row.
    let Some(id) = id else {
        return Err(join_errors(vec!["no such property: undefined".to_owned()]));
    };
    let rows = read_ledger_checked(root)?;
    let keep: Vec<Row> = rows
        .iter()
        .filter(|row| cell(row, "id") != id)
        .cloned()
        .collect();
    if keep.len() == rows.len() {
        return Err(join_errors(vec![format!("no such property: {id}")]));
    }
    write_ledger(root, &keep)?;
    let mut history = Row::new();
    history.insert("id".to_owned(), id.to_owned());
    history.insert("event".to_owned(), "retire".to_owned());
    history.insert("commit".to_owned(), crate::git::head_short(root));
    history.insert("note".to_owned(), said.to_owned());
    history.insert("result".to_owned(), "retired".to_owned());
    append_history(root, &history, now)?;
    Ok(())
}

pub fn covering<'a>(rows: &'a [Row], file: &str) -> Vec<&'a Row> {
    rows.iter()
        .filter(|row| {
            split_covers(cell(row, "covers"))
                .iter()
                .any(|entry| file == entry || file.starts_with(&format!("{entry}/")))
        })
        .collect()
}

/// The filter `changedCode` applies to one relative path: code by extension,
/// not a test, not the ledger, and no skipped folder.
pub fn is_code_file(relative: &str) -> bool {
    !relative.is_empty()
        && CODE.is_match(relative)
        && !TEST_FILE.is_match(relative)
        && !relative.starts_with("verify/")
        && !relative.split('/').any(|part| SKIP_DIRS.contains(&part))
}

fn code_member(relative: &str) -> bool {
    CODE.is_match(relative) && !TEST_FILE.is_match(relative)
}

fn changed_code_full(root: &Path, base: Option<&str>) -> (Option<String>, Vec<String>) {
    let main = ["main", "master"]
        .iter()
        .find(|name| crate::git::git(root, &["rev-parse", "--verify", "--quiet", name]).is_some());
    let branch = crate::git::git(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let whole = base.is_none()
        && (main.is_none()
            || main.copied() == branch.as_deref()
            || branch.as_deref() == Some("HEAD"));
    let reference = base.or(main.copied());
    let merge_base = if whole {
        None
    } else {
        reference.map(|reference| {
            crate::git::git(root, &["merge-base", reference, "HEAD"])
                .unwrap_or_else(|| reference.to_owned())
        })
    };
    let listed = if whole {
        crate::git::git(root, &["ls-files"]).unwrap_or_default()
    } else {
        crate::git::git(
            root,
            &[
                "diff",
                "--name-only",
                merge_base.as_deref().unwrap_or_default(),
            ],
        )
        .unwrap_or_default()
    };
    let fresh =
        crate::git::git(root, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    let mut files: BTreeSet<String> = BTreeSet::new();
    for file in listed.split('\n').chain(fresh.split('\n')) {
        if is_code_file(file) && root.join(file).exists() {
            files.insert(file.to_owned());
        }
    }
    let used = if whole {
        None
    } else {
        reference
            .filter(|reference| !reference.is_empty())
            .map(str::to_owned)
    };
    (used, files.into_iter().collect())
}

pub fn changed_code(root: &Path, base: Option<&str>) -> Vec<String> {
    changed_code_full(root, base).1
}

pub fn waived_code(root: &Path, rows: &[Row]) -> Vec<String> {
    let mut files = Vec::new();
    for row in rows.iter().filter(|row| cell(row, "kind") == "waived") {
        let first = split_covers(cell(row, "covers"))
            .first()
            .cloned()
            .unwrap_or_default();
        walk(root, &first, &mut files);
    }
    let unique: BTreeSet<String> = files.into_iter().filter(|file| code_member(file)).collect();
    unique.into_iter().collect()
}

#[derive(Debug, Default)]
pub struct Gaps {
    pub base: Option<String>,
    pub files: Vec<String>,
    pub uncovered: Vec<String>,
}

fn gaps_full(root: &Path, base: Option<&str>) -> Gaps {
    let rows = read_ledger(root);
    let (used, files) = changed_code_full(root, base);
    let uncovered = files
        .iter()
        .filter(|file| covering(&rows, file).is_empty())
        .cloned()
        .collect();
    Gaps {
        base: used,
        files,
        uncovered,
    }
}

pub fn gaps(root: &Path, base: Option<&str>) -> Vec<String> {
    gaps_full(root, base).uncovered
}

pub const PROCEDURE: &str = "No rule covers this code, so start the verification procedure: run `100x ref properties` and follow it. Extract what can exist (state), how it changes (transitions), when a step is allowed (preconditions), what is true after it (postconditions), what always holds (invariants) and what must eventually happen under stated assumptions (liveness). Check them with the property checker from the 100x skill (skills/100x/assets/property-checker.mjs) or a tool that fits, record each with 100x verify add and 100x verify run, then show each fail on planted defects with 100x verify mutate <id>. Code with no rule to extract, such as layout or copy, gets 100x verify waive with the reason.";

fn listed(items: &[String], limit: usize) -> String {
    let shown = items
        .iter()
        .take(limit)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > limit {
        format!("{shown} and {} more", items.len() - limit)
    } else {
        shown
    }
}

pub fn check_ledger(root: &Path, required: Required, base: Option<&str>) -> LedgerCheck {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    // Upstream throws when the ledger exists and cannot be read; an empty
    // ledger is the different, ordinary case below.
    let rows = match read_ledger_checked(root) {
        Ok(rows) => rows,
        Err(error) => {
            return LedgerCheck {
                errors: vec![error.message],
                warnings,
            };
        }
    };
    let proper: Vec<&Row> = rows
        .iter()
        .filter(|row| cell(row, "kind") != "waived")
        .collect();
    if required == Required::Properties && proper.is_empty() {
        errors.push("the must-not-break kind is properties, but verify/ledger.tsv holds no property. Extract them (100x ref properties) and record each with 100x verify add".to_owned());
    } else if required != Required::Off && rows.is_empty() {
        errors.push("verify/ledger.tsv is empty. Property checks are on, so every run records the properties of the code that has logic with 100x verify add, or a waiver with its reason for code with none (100x verify waive <path> --why \"<reason>\"). The owner turns this off with 100x config set verify.enabled false".to_owned());
    }
    let mut by_hand = Vec::new();
    for row in &proper {
        let (state, why, by) = match row_state_full(root, row) {
            Ok(found) => found,
            Err(error) => {
                errors.push(error.message);
                continue;
            }
        };
        if state != RowState::Holds {
            let fix = if state == RowState::Stale {
                format!(
                    " and then 100x verify sync {} --note \"<what you read>\"",
                    cell(row, "id")
                )
            } else {
                String::new()
            };
            errors.push(format!(
                "property {} is {}. {}. Fix it with 100x verify run {}{fix}",
                cell(row, "id"),
                state.as_str(),
                why,
                cell(row, "id")
            ));
        } else if by == Some(RedBy::Hand) {
            by_hand.push(cell(row, "id").to_owned());
        }
    }
    if !by_hand.is_empty() {
        let count = by_hand.len();
        warnings.push(format!(
            "{count} propert{} on a failing run typed by hand, which nothing can tell from a real one: {}. 100x verify mutate <id> --replace-red replaces it with a failing run the tool made",
            if count == 1 { "y holds" } else { "ies hold" },
            listed(&by_hand, 6)
        ));
    }
    if !rows.is_empty() || required != Required::Off {
        let found = gaps_full(root, base);
        if !found.uncovered.is_empty() {
            let count = found.uncovered.len();
            let text = format!(
                "{count} changed code file{} no rule and no waiver {}: {}. 100x verify gaps says what to do",
                if count == 1 { " has" } else { "s have" },
                match &found.base {
                    Some(base) => format!("since {base}"),
                    None => "in the project".to_owned(),
                },
                listed(&found.uncovered, 6)
            );
            if required == Required::Properties {
                errors.push(text);
            } else {
                warnings.push(text);
            }
        }
    }
    let waived = waived_code(root, &rows);
    if !waived.is_empty() {
        let count = waived.len();
        warnings.push(format!(
            "{count} code file{} waived, so no property was written for {}: {}. Say so in the report",
            if count == 1 { " is" } else { "s are" },
            if count == 1 { "it" } else { "them" },
            listed(&waived, 6)
        ));
    }
    LedgerCheck { errors, warnings }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn absolute(cwd: &Path, file: &str) -> PathBuf {
    let path = Path::new(file);
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&cwd.join(path))
    }
}

fn as_rel(root: &Path, cwd: &Path, file: &str) -> String {
    relative(root, &absolute(cwd, file))
}

fn root_of(ctx: &Ctx<'_>, asked: Option<&str>) -> PathBuf {
    if let Some(asked) = asked {
        return absolute(&ctx.cwd, asked);
    }
    if let Some(found) = crate::paths::find_project_root(&ctx.cwd, &ctx.global) {
        return found;
    }
    match crate::git::git(&ctx.cwd, &["rev-parse", "--show-toplevel"]) {
        Some(top) => PathBuf::from(top),
        None => ctx.cwd.clone(),
    }
}

fn no_property(id: &str) -> Fail {
    Fail::new(format!(
        "no property called {id}. 100x verify status lists them."
    ))
}

fn find_index(rows: &[Row], id: &str) -> Result<usize, Fail> {
    rows.iter()
        .position(|row| cell(row, "id") == id)
        .ok_or_else(|| no_property(id))
}

fn kind_line(row: &Row) -> String {
    if cell(row, "kind") == "waived" {
        "waived".to_owned()
    } else {
        format!("{}, {}", cell(row, "kind"), cell(row, "level"))
    }
}

pub const USAGE: &str = "
100x verify status
100x verify cover <path>...
100x verify gaps [--base <ref>]
100x verify add <id> --kind <kind> --property \"<sentence>\" --covers <paths> --command \"<cmd>\" --level <level>
100x verify run [<id>]
100x verify mutate <id> [--file <path>]... [--lines <from>-<to>] [--max <n>] [--seed <n>] [--jobs <n>] [--timeout <seconds>] [--edits <file>] [--min <percent>] [--replace-red] [--json] [--keep]
100x verify mutate --all [--max <n>] [--seed <n>] [--jobs <n>] [--timeout <seconds>] [--min <percent>] [--replace-red] [--json]
100x verify sync <id> --note \"<what you read>\"
100x verify amend <id> --evidence \"<why the promise changed>\" [--property ...] [--covers ...] [--command ...] [--level ...]
100x verify retire <id> --why \"<why it no longer applies>\"
100x verify waive <path>... --why \"<why no property can be written>\"
100x verify history [<id>]

Examples
  100x verify status                          Every row and its state. Exit 1 unless all hold
  100x verify mutate order                    Plant defects, count the ones caught, list the rest
  100x verify mutate order --lines 51-76      Plant defects on those lines only
  100x verify mutate --all --min 80           One report for every row. Exit 1 when a run catches under 80 percent
  100x verify mutate order --replace-red      Replace a hand-typed failing run

The ledger is in the project and in git. It travels with every branch.
  verify/ledger.tsv         one row per property: code, hash, command, level, result
  verify/history.tsv        every add, run, sync, amend, waive and retire. New lines go at the end
  verify/red/<id>.txt       the failing run on a seeded defect. A property that never failed proves nothing
  verify/mutation/<id>.txt  the report of the last mutate run
  verify/mutation/_all.txt  the report of the last mutate --all
kinds: state, transition, precondition, postcondition, invariant, liveness
levels: exhaustive, bounded, sampled. A level says what the check really does.
run refuses exhaustive when the checker says BOUNDED.

mutate plants one defect at a time in a copy of the covered code.
It runs the command on each copy and counts the defects the check noticed.
It lists every defect the check missed.
The first defect caught goes to verify/red/<id>.txt. Its header binds it to the command.
A line goes to verify/history.tsv. The copies live in the temp folder. The project's own files stay as they are.
A copy holds the files git lists (tracked, and untracked but not ignored), with node_modules linked.
A check that reads a file that git ignores is red in the copy. The refusal says which files are left out.
  --file <path>     plant defects only in this covered file. Repeat it for more files.
                    The default is every covered JavaScript or TypeScript file outside tests and verify/.
                    --file also reaches a file the default leaves out
  --lines 10-40     only edits that start between these lines of the file. Use it when code and check share one file
  --max <n>         at most n defects, picked by --seed (default 300, seed 1). One seed always picks the same defects
  --jobs <n>        n copies run at once (default 1). Raise it only if the command can run twice at once
  --timeout <s>     seconds a defect may run, from 1 to 600. The default is three times the unmodified run plus five seconds, from 10 to 600.
                    A defect that runs past it counts as caught, and the report counts those beside the score. On a busy machine, raise it and read the count of timeouts
  --edits <file>    for another language: a JSON list of [{ \"file\", \"find\", \"replace\", \"why\" }]. Only those edits run. Each find text appears once
  --min <percent>   exit 1 when the check catches less than this share of defects. A defect that only ran out of time does not count toward it
  --replace-red     replace a hand-typed failing run with the first defect caught. Without it the file stays
  --json            print the counts and every defect as JSON
  --keep            keep the copies in the temp folder and say where they are, so that a defect can be run by hand. Delete the folder afterwards
  --all             measure every property and write one report. Properties with the same command, code and level are one run.
                    Not measured: waived properties, red checks, and properties with no JavaScript or TypeScript
mutate refuses to run when the check is red on the unmodified code.
A survivor is a gap, or an edit that changes nothing visible. Only a reader can tell which.
Edits are single and come from a fixed list. They read JavaScript and TypeScript only.

holds      green, the code is as last synced, a failing run on file
stale      the covered code changed after the last sync. Read the change, run, then sync
broken     the last run failed. Fix the code. If the promise changed on purpose, amend it with the evidence
unproven   green, but no failing run is on file
unchecked  never run

cover and gaps say which rule covers code. Code with no rule or waiver starts the procedure in 100x ref properties.
--root <folder> uses another project.
status and gaps exit 1, and cover exits 2, when something needs work.
";

const ONE_PROPERTY: &[&str] = &["run", "mutate", "sync", "amend", "retire", "history"];

fn history_line(row: &Row) -> String {
    format!(
        "{}  {}  {}  {}  {}  {}",
        cell(row, "ts"),
        cell(row, "id"),
        cell(row, "event"),
        cell(row, "commit"),
        cell(row, "result"),
        cell(row, "note")
    )
}

/// The words `mutate` reads, rebuilt from the one parse of `verify`'s argv:
/// an option written before `mutate` still reaches it, as upstream's single
/// `parseArgs` call does, and options that only other subcommands use are left
/// behind.
fn mutate_argv(parsed: &crate::args::Parsed, rest: &[&str]) -> Vec<String> {
    const VALUES: &[&str] = &[
        "file", "lines", "max", "seed", "jobs", "timeout", "edits", "min",
    ];
    const FLAGS: &[&str] = &["replace-red", "json", "keep", "all"];
    let mut argv = Vec::new();
    for name in VALUES {
        for value in parsed.values(name) {
            argv.push(format!("--{name}={value}"));
        }
    }
    for name in FLAGS {
        if parsed.flag(name) {
            argv.push(format!("--{name}"));
        }
    }
    // `mutate` reads its positionals from the same parse; `--` keeps a word
    // that starts with a dash a positional.
    argv.push("--".to_owned());
    argv.extend(rest.iter().map(|word| (*word).to_owned()));
    argv
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = crate::args::parse(
        argv,
        &[
            ("root", true),
            ("base", true),
            ("kind", true),
            ("property", true),
            ("covers", true),
            ("command", true),
            ("level", true),
            ("note", true),
            ("evidence", true),
            ("why", true),
            ("file", true),
            ("lines", true),
            ("max", true),
            ("seed", true),
            ("jobs", true),
            ("timeout", true),
            ("edits", true),
            ("min", true),
            ("replace-red", false),
            ("json", false),
            ("keep", false),
            ("all", false),
        ],
        true,
    )?;
    let sub = parsed.positionals.first().map(String::as_str);
    let rest: Vec<&str> = parsed
        .positionals
        .iter()
        .skip(1)
        .map(String::as_str)
        .collect();
    if let Some(name) = sub
        && ONE_PROPERTY.contains(&name)
        && rest.len() > 1
        && !parsed.flag("all")
    {
        let after = format!("\"{}\" came after {}", rest[1..].join(" "), rest[0]);
        let extra = if name == "mutate" {
            "Name the files to plant defects in with --file <path>. "
        } else {
            ""
        };
        return Err(Fail::new(format!(
            "100x verify {name} takes one property, and {after}. {extra}100x verify --help shows the options."
        )));
    }
    let root = root_of(ctx, parsed.value("root").filter(|text| !text.is_empty()));
    if sub == Some("mutate") {
        return mutate::run(ctx, &root, &mutate_argv(&parsed, &rest));
    }
    let now = Utc::now();
    let mut rows = read_ledger_checked(&root)?;

    match sub {
        Some("add") => {
            let Some(id) = rest.first().filter(|id| !id.is_empty()) else {
                return Err(Fail::new(
                    "Usage: 100x verify add <id> --kind <kind> --property \"<sentence>\" --covers <paths> --command \"<cmd>\" --level <level>",
                ));
            };
            let row = add_row(
                &root,
                NewRow {
                    id,
                    kind: parsed.value("kind"),
                    property: parsed.value("property"),
                    covers: parsed.value("covers"),
                    command: parsed.value("command"),
                    level: parsed.value("level"),
                },
                now,
            )?;
            let id = cell(&row, "id");
            ctx.say(format!(
                "added {id}. Next: 100x verify run {id}, then 100x verify mutate {id} plants defects and keeps the first one the check catches as its failing run. A failing run saved by hand in verify/red/{id}.txt is accepted too, and named as typed by hand"
            ));
            Ok(0)
        }
        Some("waive") => {
            if rest.is_empty() {
                return Err(Fail::new(
                    "Usage: 100x verify waive <path>... --why \"<why no property can be written>\"",
                ));
            }
            let paths: Vec<String> = rest
                .iter()
                .map(|file| as_rel(&root, &ctx.cwd, file))
                .collect();
            let added = waive(&root, &paths, parsed.value("why").unwrap_or_default(), now)?;
            ctx.say(if added.is_empty() {
                "already waived".to_owned()
            } else {
                format!("waived {}", added.join(", "))
            });
            Ok(0)
        }
        Some("run") => {
            let list: Vec<usize> = match rest.first().copied().filter(|id| !id.is_empty()) {
                Some(id) => vec![find_index(&rows, id)?],
                None => rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| cell(row, "kind") != "waived")
                    .map(|(index, _)| index)
                    .collect(),
            };
            if list.is_empty() {
                return Err(Fail::new(
                    "the ledger holds no property to run. Add one with 100x verify add.",
                ));
            }
            let mut failed = 0;
            for &index in &list {
                ctx.say(format!("$ {}", cell(&rows[index], "command")));
                let result = run_row(
                    &root,
                    &mut rows[index],
                    Duration::from_secs(600),
                    Utc::now(),
                )?;
                ctx.say(format!(
                    "{}  {}. {}, {}, {}",
                    if result.ok { "pass" } else { "FAIL" },
                    cell(&rows[index], "id"),
                    cell(&rows[index], "kind"),
                    cell(&rows[index], "level"),
                    result.note
                ));
                if !result.ok {
                    failed += 1;
                    let trimmed = result.output.trim();
                    let lines: Vec<&str> = trimmed.split('\n').collect();
                    let start = lines.len().saturating_sub(15);
                    let text = lines[start..]
                        .iter()
                        .map(|line| format!("    {line}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    ctx.say(text);
                }
            }
            write_ledger(&root, &rows)?;
            for &index in &list {
                let (state, why, _) = row_state_full(&root, &rows[index])?;
                if state != RowState::Holds && state != RowState::Broken {
                    ctx.say(format!(
                        "needs  {}. {}. {why}",
                        cell(&rows[index], "id"),
                        state.as_str()
                    ));
                }
            }
            Ok(if failed > 0 { 1 } else { 0 })
        }
        Some("sync") => {
            // Upstream compares the id against JS undefined, which matches no row.
            let Some(id) = rest.first().copied() else {
                return Err(no_property("undefined"));
            };
            let index = find_index(&rows, id)?;
            sync_row(
                &root,
                &mut rows[index],
                parsed.value("note").unwrap_or_default(),
                now,
            )?;
            write_ledger(&root, &rows)?;
            ctx.say(format!("synced {id} to the code as it is now"));
            Ok(0)
        }
        Some("amend") => {
            let Some(id) = rest.first().copied() else {
                return Err(no_property("undefined"));
            };
            let index = find_index(&rows, id)?;
            amend_row(
                &root,
                &mut rows[index],
                Amend {
                    property: parsed.value("property"),
                    covers: parsed.value("covers"),
                    command: parsed.value("command"),
                    level: parsed.value("level"),
                },
                parsed.value("evidence").unwrap_or_default(),
                now,
            )?;
            write_ledger(&root, &rows)?;
            ctx.say(format!(
                "amended {id}, and it is unchecked until it runs again. The old wording is in verify/history.tsv"
            ));
            Ok(0)
        }
        Some("retire") => {
            let id = rest.first().copied();
            retire_row(&root, id, parsed.value("why").unwrap_or_default(), now)?;
            if let Some(id) = id {
                ctx.say(format!("retired {id}. verify/history.tsv keeps the row"));
            }
            Ok(0)
        }
        Some("history") => {
            let filter = rest.first().copied().filter(|id| !id.is_empty());
            let history = read_rows(&history_file(&root), HISTORY_COLUMNS)?;
            let list: Vec<&Row> = history
                .iter()
                .filter(|row| filter.is_none() || Some(cell(row, "id")) == filter)
                .collect();
            if list.is_empty() {
                ctx.say("(no history yet)");
            } else {
                ctx.say(
                    list.iter()
                        .map(|row| history_line(row))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            Ok(0)
        }
        Some(kind @ ("cover" | "gaps")) => {
            let found = gaps_full(&root, parsed.value("base"));
            let files: Vec<String> = if kind == "cover" {
                rest.iter()
                    .map(|file| as_rel(&root, &ctx.cwd, file))
                    .collect()
            } else {
                found.files.clone()
            };
            if kind == "cover" && files.is_empty() {
                return Err(Fail::new("Usage: 100x verify cover <path>..."));
            }
            let mut uncovered = 0;
            for file in &files {
                let hit = covering(&rows, file);
                if hit.is_empty() {
                    uncovered += 1;
                    ctx.say(format!("NO RULE  {file}"));
                } else {
                    let by = hit
                        .iter()
                        .map(|row| {
                            let id = cell(row, "id");
                            if cell(row, "kind") == "waived" {
                                format!("{id} (waived)")
                            } else {
                                id.to_owned()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    ctx.say(format!("covered  {file}  by {by}"));
                }
            }
            if kind == "gaps" && files.is_empty() {
                ctx.say(match &found.base {
                    Some(base) => format!("No changed code since {base}."),
                    None => "No code files in the project.".to_owned(),
                });
            }
            if uncovered > 0 {
                ctx.say("");
                ctx.say(PROCEDURE);
            }
            Ok(if uncovered > 0 {
                if kind == "cover" { 2 } else { 1 }
            } else {
                0
            })
        }
        Some("status") | None => {
            if rows.is_empty() {
                ctx.say(format!("The ledger is empty. {PROCEDURE}"));
                return Ok(if sub == Some("status") { 1 } else { 0 });
            }
            let mut needs = 0;
            let mut by_hand = Vec::new();
            let mut holding = 0;
            for row in &rows {
                let (state, why, by) = row_state_full(&root, row)?;
                if state != RowState::Holds && state != RowState::Waived {
                    needs += 1;
                }
                if state == RowState::Holds {
                    holding += 1;
                    if by == Some(RedBy::Hand) {
                        by_hand.push(cell(row, "id").to_owned());
                    }
                }
                let detail = if state == RowState::Holds || state == RowState::Waived {
                    cell(row, "property")
                } else {
                    &why
                };
                ctx.say(format!(
                    "{:<9}  {}  {}  {detail}",
                    state.as_str(),
                    cell(row, "id"),
                    kind_line(row)
                ));
            }
            if !by_hand.is_empty() {
                ctx.say(format!(
                    "\nnote  {} of {holding} holding propert{} on a failing run typed by hand, which nothing can tell from a real one: {}. 100x verify mutate <id> --replace-red replaces it with a failing run the tool made.",
                    by_hand.len(),
                    if holding == 1 { "y rests" } else { "ies rest" },
                    listed(&by_hand, 8)
                ));
            }
            if let Some(note) = drift::drift_note(&drift::drift(&root, &rows)) {
                ctx.say(format!("\n{note}"));
            }
            Ok(if needs > 0 { 1 } else { 0 })
        }
        Some(other) => Err(Fail::new(format!(
            "unknown verify command \"{other}\". Run `100x verify --help`."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn row(pairs: &[(&str, &str)]) -> Row {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(path, text).expect("write");
    }

    #[test]
    fn a_waived_id_keeps_only_ascii_letters_and_digits() {
        assert_eq!(
            WAIVED_ID.replace_all("\u{212A}mjs", "-").to_lowercase(),
            "-mjs"
        );
    }

    #[test]
    fn a_bounded_marker_before_a_non_ascii_letter_counts() {
        assert!(BOUNDED_LINE.is_match("\u{2028}BOUNDED\u{e9}"));
    }

    #[test]
    fn a_regular_file_where_the_verify_folder_belongs_reads_as_no_rows() {
        let temp = tempfile::tempdir().expect("temp");
        write(&temp.path().join("verify"), "not a folder");
        let rows = read_rows(&ledger_file(temp.path()), LEDGER_COLUMNS).expect("no rows");
        assert!(rows.is_empty(), "{rows:?}");
    }

    #[test]
    fn split_covers_trims_and_drops_empties() {
        assert_eq!(
            split_covers(" ./src/a.mjs, src/b/ ,, /abs/ "),
            vec!["src/a.mjs", "src/b", "/abs"]
        );
        assert!(split_covers("").is_empty());
    }

    #[test]
    fn one_line_collapses_only_js_whitespace() {
        assert_eq!(one_line("  a \t b  "), "a b");
        assert_eq!(one_line("a\u{feff}b"), "a b");
        assert_eq!(one_line("a\u{85}b"), "a\u{85}b");
    }

    #[test]
    fn is_code_file_keeps_code_out_of_tests_and_the_ledger() {
        assert!(is_code_file("src/a.mjs"));
        assert!(is_code_file("src/a.ts"));
        assert!(!is_code_file("src/a.test.mjs"));
        assert!(!is_code_file("tests/a.mjs"));
        assert!(!is_code_file("verify/check.mjs"));
        assert!(!is_code_file("node_modules/a.js"));
        assert!(!is_code_file("README.md"));
    }

    #[cfg(not(windows))]
    #[test]
    #[allow(
        clippy::join_absolute_paths,
        reason = "a backslash starts a file name on POSIX"
    )]
    fn a_backslash_starts_a_file_name_not_a_cover_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        write(&temp.path().join("\\a.mjs"), "export const a = 1;\n");
        let found = covers_hash(temp.path(), &["\\a.mjs".to_owned()]).expect("hash");
        assert!(found.missing.is_empty(), "{:?}", found.missing);
        assert_eq!(found.files, 1);
    }

    #[test]
    fn covers_hash_follows_bytes_and_names_a_missing_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        write(&temp.path().join("src/a.mjs"), "export const a = 1;\n");
        write(&temp.path().join("src/b.mjs"), "export const b = 2;\n");
        let covers = vec!["src".to_owned()];
        let first = covers_hash(temp.path(), &covers).expect("hash");
        assert_eq!(first.files, 2);
        assert!(first.missing.is_empty());
        let same = covers_hash(temp.path(), &covers).expect("hash");
        assert_eq!(same.hash, first.hash);
        write(&temp.path().join("src/a.mjs"), "export const a = 3;\n");
        assert_ne!(
            covers_hash(temp.path(), &covers).expect("hash").hash,
            first.hash
        );
        let gone = covers_hash(temp.path(), &["src/gone.mjs".to_owned()]).expect("hash");
        assert_eq!(gone.missing, vec!["src/gone.mjs"]);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_covered_file_stops_the_hash_and_names_it() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("src/a.mjs");
        write(&file, "export const a = 1;\n");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).expect("chmod");
        let Err(error) = covers_hash(temp.path(), &["src".to_owned()]) else {
            panic!("an unreadable covered file must stop the hash");
        };
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(error.message.contains("src/a.mjs"), "{}", error.message);
        assert!(
            error.message.contains("Could not read"),
            "{}",
            error.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_covered_folder_stops_the_hash_and_names_it() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let folder = temp.path().join("src/sub");
        write(&folder.join("a.mjs"), "export const a = 1;\n");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).expect("chmod");
        let Err(error) = covers_hash(temp.path(), &["src".to_owned()]) else {
            panic!("an unreadable covered folder must stop the hash");
        };
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(
            error.message.contains("Could not read"),
            "{}",
            error.message
        );
        assert!(error.message.contains("src/sub"), "{}", error.message);
    }

    #[test]
    fn covers_hash_hashes_a_file_once_when_a_cover_is_also_under_another() {
        let temp = tempfile::tempdir().expect("tempdir");
        write(&temp.path().join("src/a.mjs"), "export const a = 1;\n");
        let once = covers_hash(temp.path(), &["src".to_owned()]).expect("hash");
        let twice =
            covers_hash(temp.path(), &["src".to_owned(), "src/a.mjs".to_owned()]).expect("hash");
        assert_eq!(twice.hash, once.hash);
    }

    #[cfg(unix)]
    #[test]
    fn covers_hash_sorts_file_names_by_utf16_code_units() {
        assert_eq!(
            utf16_cmp("😀.mjs", "\u{FFFD}.mjs"),
            std::cmp::Ordering::Less
        );
        let temp = tempfile::tempdir().expect("tempdir");
        write(&temp.path().join("src/😀.mjs"), "smile\n");
        write(&temp.path().join("src/\u{FFFD}.mjs"), "replacement\n");
        let found = covers_hash(temp.path(), &["src".to_owned()]).expect("hash");
        let mut expected = Sha256::new();
        for file in ["src/😀.mjs", "src/\u{FFFD}.mjs"] {
            expected.update(file.as_bytes());
            expected.update([0]);
            expected.update(fs::read(temp.path().join(file)).expect("read"));
            expected.update([0]);
        }
        assert_eq!(found.hash, short(&format!("{:x}", expected.finalize())));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_loop_is_not_walked_and_touching_a_file_does_not_change_the_hash() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        write(&src.join("a.mjs"), "a\n");
        std::os::unix::fs::symlink("..", src.join("loop")).expect("symlink");
        let hashed = covers_hash(temp.path(), &["src".to_owned()]).expect("hash");
        assert_eq!(hashed.files, 1);
    }

    #[test]
    fn red_run_round_trips_and_detects_an_edit() {
        let body = "FAIL  a. it broke\nsecond line\n";
        let text = red_run(
            "node  check.mjs",
            "lib/a.mjs:3\ncompare: < becomes <=",
            Some(1),
            body,
        );
        assert!(text.starts_with(RED_MAGIC));
        let read = read_red_run(&text);
        assert_eq!(read.by, RedBy::Tool);
        assert!(read.intact);
        assert_eq!(read.command.as_deref(), Some("node check.mjs"));
        assert_eq!(read.body, body);
        assert_eq!(read.digest.as_deref(), Some(body_digest(body).as_str()));
        assert!(!read_red_run(&text.replace("second", "other")).intact);
        assert!(read_red_run(&text.replace('\n', "\r\n")).intact);
        assert_eq!(
            read_red_run("FAIL  by hand\n"),
            RedRun::hand("FAIL  by hand\n".to_owned())
        );
        assert_eq!(
            read_red_run("# made by 100x verify mutate\n# command: x\n")
                .broken
                .as_deref(),
            Some("its header is cut short")
        );
    }

    #[test]
    fn red_proof_accepts_a_whole_tool_run_or_a_hand_typed_fail() {
        let temp = tempfile::tempdir().expect("tempdir");
        let red = temp.path().join("verify/red");
        fs::create_dir_all(&red).expect("red");
        let ask = |named: Option<&str>| red_proof(temp.path(), "a", named, Some("node  check.mjs"));
        assert!(
            ask(None)
                .unwrap_err()
                .starts_with("no failing run in verify/red/a.txt.")
        );
        let text = red_run("node check.mjs", "x", Some(1), "FAIL  a. no\n");
        write(&red.join("a.txt"), &text);
        assert_eq!(ask(None), Ok(RedBy::Tool));
        write(
            &red.join("a.txt"),
            &red_run("node check.mjs", "x", Some(1), "pass  a. nothing failed\n"),
        );
        assert_eq!(
            ask(None).unwrap_err(),
            "verify/red/a.txt has no FAIL line, so it does not show the check failing"
        );
        write(&red.join("a.txt"), "FAIL  a. typed by hand\n");
        assert_eq!(ask(None), Ok(RedBy::Hand));
        write(&red.join("a.txt"), &text);
        assert_eq!(ask(Some("verify/red/a.txt")), Ok(RedBy::Tool));
        assert_eq!(
            ask(Some("../a.txt")),
            Ok(RedBy::Tool),
            "a name that leaves the project is ignored"
        );
        fs::write(red.join("a.txt"), b"FAIL  a. typed by hand \xFF\n").expect("write");
        assert_eq!(
            ask(None),
            Ok(RedBy::Hand),
            "invalid bytes are read lossily, not as a missing run"
        );
    }

    #[test]
    fn verdict_needs_exit_zero_no_timeout_and_no_fail_line() {
        let exhaustive = row(&[("level", "exhaustive")]);
        assert_eq!(
            verdict_of(&exhaustive, Some(0), false, 0.0, "ok\n"),
            Verdict {
                ok: true,
                note: "exit 0".to_owned()
            }
        );
        assert_eq!(
            verdict_of(&exhaustive, Some(2), false, 0.0, "").note,
            "exit 2"
        );
        assert_eq!(
            verdict_of(&exhaustive, Some(0), false, 0.0, "ok\rFAIL  a. no\n").note,
            "exit 0 but the output has a FAIL line"
        );
        assert_eq!(
            verdict_of(&exhaustive, Some(0), false, 0.0, "ok\u{2028}FAIL  a. no\n").note,
            "exit 0 but the output has a FAIL line"
        );
        assert_eq!(
            verdict_of(&exhaustive, None, true, 12.6, "").note,
            "timed out after 13 s"
        );
        assert!(!verdict_of(&exhaustive, Some(0), true, 3.0, "").ok);
        assert_eq!(
            verdict_of(&exhaustive, Some(0), false, 0.0, "BOUNDED. stopped\n").note,
            "the ledger says exhaustive but the checker reported BOUNDED. Raise its limits, or change the level to bounded"
        );
        assert!(
            verdict_of(
                &row(&[("level", "bounded")]),
                Some(0),
                false,
                0.0,
                "BOUNDED.\n"
            )
            .ok
        );
        assert_eq!(
            verdict_of(
                &row(&[("level", "sampled")]),
                Some(0),
                false,
                0.0,
                "FAIL  guard:pay. no\n"
            )
            .note,
            "exit 0 but the output has a FAIL line"
        );
        assert!(
            verdict_of(
                &row(&[("level", "sampled")]),
                Some(0),
                false,
                0.0,
                "not a FAIL line\n"
            )
            .ok
        );
    }

    #[test]
    fn a_wrong_row_is_refused_in_a_sentence_that_says_what_to_do() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        write(&root.join("src/pay.mjs"), "export const pay = 1;\n");
        let good = row(&[
            ("id", "pay-rule"),
            ("kind", "invariant"),
            (
                "property",
                "A payment never exceeds what is owed on the order",
            ),
            ("covers", "src/pay.mjs"),
            ("command", "true"),
            ("level", "exhaustive"),
        ]);
        let faults = |key: &str, value: &str| {
            let mut next = good.clone();
            next.insert(key.to_owned(), value.to_owned());
            check_row(root, &next)
        };
        assert!(check_row(root, &good).is_empty());
        assert_eq!(
            faults("id", "Pay Rule"),
            vec!["id must be lowercase words joined by hyphens"]
        );
        assert_eq!(
            faults("kind", "idea"),
            vec![
                "kind must be one of state, transition, precondition, postcondition, invariant, liveness"
            ]
        );
        assert_eq!(
            faults("property", "always"),
            vec!["property must be one plain sentence that says what always holds"]
        );
        assert_eq!(
            faults("covers", "../outside"),
            vec![
                "covers names paths that do not exist: ../outside",
                "covers must stay inside the project"
            ]
        );
    }

    fn seeded_project() -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("tempdir");
        write(&temp.path().join("src/pay.mjs"), "export const pay = 1;\n");
        temp
    }

    #[test]
    fn a_row_holds_only_after_a_green_run_and_a_failing_run_on_file() {
        let temp = seeded_project();
        let root = temp.path();
        let now = Utc::now();
        let row = add_row(
            root,
            NewRow {
                id: "pay-rule",
                kind: Some("invariant"),
                property: Some("A payment never exceeds what is owed on the order"),
                covers: Some("src/pay.mjs"),
                command: Some("true"),
                level: Some("exhaustive"),
            },
            now,
        )
        .expect("add");
        assert_eq!(cell(&row, "status"), "unchecked");
        assert_eq!(cell(&row, "red"), "verify/red/pay-rule.txt");
        assert_eq!(row_state(root, &row).expect("state"), RowState::Unchecked);
        assert!(
            add_row(
                root,
                NewRow {
                    id: "pay-rule",
                    kind: Some("invariant"),
                    property: Some("A payment never exceeds what is owed on the order"),
                    covers: Some("src/pay.mjs"),
                    command: Some("true"),
                    level: Some("exhaustive"),
                },
                now
            )
            .is_err()
        );

        let mut row = read_ledger(root).remove(0);
        assert!(
            run_row(root, &mut row, Duration::from_secs(10), now)
                .expect("run")
                .ok
        );
        assert_eq!(row_state(root, &row).expect("state"), RowState::Unproven);
        write(
            &red_file(root, "pay-rule"),
            "FAIL  pay-rule. typed by hand\n",
        );
        assert_eq!(row_state(root, &row).expect("state"), RowState::Holds);

        write(&root.join("src/pay.mjs"), "export const pay = 2;\n");
        assert_eq!(row_state(root, &row).expect("state"), RowState::Stale);
        assert!(sync_row(root, &mut row, "a short note", now).is_err());
        assert!(sync_row(root, &mut row, "read the change, only a number moved", now).is_err());
        assert!(
            run_row(root, &mut row, Duration::from_secs(10), now)
                .expect("run")
                .ok
        );
        sync_row(root, &mut row, "read the change, only a number moved", now).expect("sync");
        assert_eq!(row_state(root, &row).expect("state"), RowState::Holds);

        amend_row(
            root,
            &mut row,
            Amend {
                command: Some("false"),
                ..Amend::default()
            },
            "the check now fails on purpose, for this test",
            now,
        )
        .expect("amend");
        assert_eq!(cell(&row, "status"), "unchecked");
        let failed = run_row(root, &mut row, Duration::from_secs(10), now).expect("run");
        assert_eq!((failed.ok, failed.note.as_str()), (false, "exit 1"));
        assert_eq!(row_state(root, &row).expect("state"), RowState::Broken);
        let events: Vec<String> = read_history(root)
            .iter()
            .map(|line| format!("{}/{}", cell(line, "event"), cell(line, "result")))
            .collect();
        assert_eq!(
            events,
            vec![
                "add/unchecked",
                "run/holds",
                "run/holds",
                "sync/holds",
                "amend/unchecked",
                "run/broken"
            ]
        );

        assert!(
            retire_row(
                root,
                Some("pay-rule"),
                "orders moved to another service",
                now
            )
            .is_ok()
        );
        assert!(read_ledger(root).is_empty());
        assert_eq!(
            read_history(root).last().map(|line| cell(line, "result")),
            Some("retired")
        );
    }

    #[test]
    fn a_sentence_of_twelve_utf16_units_is_long_enough() {
        // Node measures `String.length`: an astral character counts twice.
        assert_eq!(text_len("looks fine👍"), 12);
        assert_eq!(text_len("looks fin👍"), 11);
        let temp = seeded_project();
        let root = temp.path();
        let now = Utc::now();
        let value = row(&[
            ("id", "pay-rule"),
            ("kind", "invariant"),
            ("property", "looks fine👍"),
            ("covers", "src/pay.mjs"),
            ("command", "true"),
            ("level", "sampled"),
            ("status", "unchecked"),
        ]);
        assert_eq!(check_row(root, &value), Vec::<String>::new());
        write_ledger(root, std::slice::from_ref(&value)).expect("ledger");
        let mut current = value.clone();
        let refused = sync_row(root, &mut current, "looks fine👍", now).expect_err("unchecked");
        assert!(!refused.message.contains("--note"), "{}", refused.message);
        let mut current = value.clone();
        amend_row(root, &mut current, Amend::default(), "looks fine👍", now).expect("amend");
        retire_row(root, Some("pay-rule"), "looks fine👍", now).expect("retire");
        assert!(waive(root, &["src/pay.mjs".to_owned()], "looks fine👍", now).is_ok());
    }

    #[test]
    fn an_unreadable_ledger_fails_check_ledger() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(ledger_dir(root)).expect("ledger dir");
        fs::create_dir(ledger_file(root)).expect("a ledger that cannot be read");
        let check = check_ledger(root, Required::Off, None);
        let errors = check.errors.join("\n");
        assert!(errors.contains("could not be read"), "{errors}");
    }

    #[test]
    fn a_waiver_is_its_own_state_and_two_paths_never_share_an_id() {
        let temp = seeded_project();
        let root = temp.path();
        write(&root.join("src/a-b.mjs"), "export const a = 1;\n");
        write(&root.join("src/a/b.mjs"), "export const b = 2;\n");
        let now = Utc::now();
        assert!(
            waive(
                root,
                &["src/none.mjs".to_owned()],
                "nothing to state at all",
                now
            )
            .is_err()
        );
        let added = waive(
            root,
            &["src/a-b.mjs".to_owned(), "src/a".to_owned()],
            "constants, nothing to state here",
            now,
        )
        .expect("waive");
        assert_eq!(added, vec!["waived-src-a-b-mjs", "waived-src-a"]);
        let rows = read_ledger(root);
        assert_eq!(rows.len(), 2);
        let waiver = &rows[0];
        assert_eq!(row_state(root, waiver).expect("state"), RowState::Waived);
        let mut waiver = waiver.clone();
        assert_eq!(
            sync_row(root, &mut waiver, "read the change only", now)
                .unwrap_err()
                .message,
            "a waiver has nothing to sync."
        );
        let warning = check_ledger(root, Required::Any, None).warnings.join("\n");
        assert!(
            warning.contains(
                "2 code files are waived, so no property was written for them: src/a-b.mjs, src/a/b.mjs. Say so in the report"
            ),
            "{warning}"
        );
    }

    #[test]
    fn check_ledger_asks_for_properties_only_when_the_run_says_so() {
        let temp = seeded_project();
        let root = temp.path();
        assert!(check_ledger(root, Required::Off, None).errors.is_empty());
        assert!(
            check_ledger(root, Required::Properties, None).errors[0].contains("holds no property")
        );
        assert!(check_ledger(root, Required::Any, None).errors[0].contains("ledger.tsv is empty"));
        add_row(
            root,
            NewRow {
                id: "pay-rule",
                kind: Some("invariant"),
                property: Some("A payment never exceeds what is owed on the order"),
                covers: Some("src/pay.mjs"),
                command: Some("true"),
                level: Some("exhaustive"),
            },
            Utc::now(),
        )
        .expect("add");
        let errors = check_ledger(root, Required::Off, None).errors;
        assert!(
            errors[0].contains(
                "property pay-rule is unchecked. never run. Fix it with 100x verify run pay-rule"
            ),
            "{errors:?}"
        );
    }

    #[test]
    fn cover_and_status_exit_codes_match_the_upstream() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        write(&root.join("src/a.mjs"), "export const a = 1;\n");
        let global = temp.path().join("global");
        let (code, out, _) = crate::cli::tests::run_in(root, &global, &["verify", "status"]);
        assert_eq!(code, 1);
        assert!(out.starts_with("The ledger is empty. No rule covers this code"));
        let (code, out, _) =
            crate::cli::tests::run_in(root, &global, &["verify", "cover", "src/a.mjs"]);
        assert_eq!(code, 2);
        assert!(out.starts_with("NO RULE  src/a.mjs"));
        let (code, _, _) = crate::cli::tests::run_in(
            root,
            &global,
            &[
                "verify",
                "waive",
                "src/a.mjs",
                "--why",
                "layout only, nothing to state",
            ],
        );
        assert_eq!(code, 0);
        let (code, out, _) =
            crate::cli::tests::run_in(root, &global, &["verify", "cover", "src/a.mjs"]);
        assert_eq!(code, 0);
        assert!(out.contains("covered  src/a.mjs  by waived-src-a-mjs (waived)"));
        let (code, out, _) = crate::cli::tests::run_in(root, &global, &["verify", "status"]);
        assert_eq!(code, 0);
        assert!(out.starts_with("waived "));
        let (code, out, _) = crate::cli::tests::run_in(root, &global, &["verify", "history"]);
        assert_eq!(code, 0);
        assert!(out.contains("waive"));
    }

    #[test]
    fn a_command_that_reads_stdin_gets_an_empty_one() {
        let ran = run_command(&std::env::temp_dir(), "cat", Duration::from_secs(5)).expect("runs");
        assert!(!ran.timed_out);
        assert_eq!(ran.status, Some(0));
        assert_eq!(ran.output, "");
        assert!(ran.seconds < 3.0, "cat ran for {} s", ran.seconds);
    }

    #[cfg(unix)]
    #[test]
    fn output_past_the_cap_kills_the_child_and_leaves_no_exit_status() {
        let ran = run_command_with_cap(
            &std::env::temp_dir(),
            "i=0; while [ $i -lt 4000 ]; do printf 'aaaaaaaaaa'; i=$((i+1)); done",
            Duration::from_secs(30),
            Capture::Split,
            1024,
        )
        .expect("runs");
        assert!(ran.output.len() <= 1024, "kept {} bytes", ran.output.len());
        assert_eq!(ran.status, None, "an overflowed run has no exit status");
        assert!(!ran.timed_out, "an overflow is not a timeout");
        assert!(ran.seconds < 5.0, "the run took {} s", ran.seconds);
    }

    #[cfg(unix)]
    #[test]
    fn output_just_past_the_cap_is_an_overflow_even_when_the_child_exits_first() {
        for _ in 0..300 {
            let ran = run_command_with_cap(
                &std::env::temp_dir(),
                "head -c 2048 /dev/zero",
                Duration::from_secs(5),
                Capture::Split,
                1024,
            )
            .expect("runs");
            assert_eq!(ran.status, None, "an overflowed run has no exit status");
            assert!(ran.output.len() <= 1024, "kept {} bytes", ran.output.len());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_background_process_that_holds_stdout_is_killed_at_the_deadline() {
        let ran = run_command(
            &std::env::temp_dir(),
            "sleep 30 & echo $!",
            Duration::from_millis(300),
        )
        .expect("runs");
        assert!(ran.timed_out);
        assert!(ran.seconds < 5.0, "the run took {} s", ran.seconds);
        let pid: u32 = ran.output.trim().parse().expect("a pid");
        let mut gone = false;
        for _ in 0..100 {
            let status = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("kill -0");
            if !status.success() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(gone, "sleep {pid} still runs after the deadline");
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_in_its_own_session_does_not_hold_the_run_past_the_deadline() {
        if Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let started = Instant::now();
        let ran = run_command(
            &std::env::temp_dir(),
            "python3 -c \"import subprocess;p=subprocess.Popen(['sleep','99999'],start_new_session=True);print(p.pid,flush=True);p.wait()\"",
            Duration::from_secs(1),
        )
        .expect("runs");
        let elapsed = started.elapsed();
        assert!(ran.timed_out);
        assert!(elapsed < Duration::from_secs(5), "the run took {elapsed:?}");
        if let Some(pid) = ran
            .output
            .split_whitespace()
            .next()
            .and_then(|word| word.parse::<u32>().ok())
        {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_row_keeps_stdout_before_stderr_as_spawn_sync_does() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut value = row(&[
            ("id", "row-out"),
            ("kind", "state"),
            ("covers", ""),
            (
                "command",
                "printf a; sleep 0.1; printf b >&2; sleep 0.1; printf c",
            ),
            ("level", "sampled"),
        ]);
        let ran =
            run_row(temp.path(), &mut value, Duration::from_secs(5), Utc::now()).expect("runs");
        assert_eq!(ran.output, "acb");
    }

    #[cfg(unix)]
    #[test]
    fn a_row_keeps_the_head_of_a_long_run() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut value = row(&[
            ("id", "row-long"),
            ("kind", "state"),
            ("covers", ""),
            (
                "command",
                "printf 'FAIL  long. broke\\n'; yes a | head -c 9000000",
            ),
            ("level", "sampled"),
        ]);
        let ran =
            run_row(temp.path(), &mut value, Duration::from_secs(20), Utc::now()).expect("runs");
        assert!(
            ran.output.starts_with("FAIL  long. broke\n"),
            "the head of the output is gone"
        );
        assert_eq!(ran.note, "exit 0 but the output has a FAIL line");
    }

    #[cfg(unix)]
    #[test]
    fn stdout_and_stderr_arrive_in_one_buffer_in_arrival_order() {
        let ran = run_command(
            &std::env::temp_dir(),
            "printf a; sleep 0.1; printf b >&2; sleep 0.1; printf c",
            Duration::from_secs(5),
        )
        .expect("runs");
        assert_eq!(ran.output, "abc");
    }

    #[test]
    fn a_leading_slash_in_covers_names_a_path_inside_the_project() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        write(&root.join("src/a.mjs"), "export const a = 1;\n");
        let found = covers_hash(root, &["/src/a.mjs".to_owned()]).expect("hash");
        assert!(found.missing.is_empty());
        assert_eq!(found.files, 1);
    }

    #[test]
    fn a_path_outside_the_project_is_named_with_dot_dot() {
        assert_eq!(
            relative(
                Path::new("/tmp/study/proj"),
                Path::new("/tmp/study/other/a.mjs")
            ),
            "../other/a.mjs"
        );
        assert_eq!(
            relative(
                Path::new("/tmp/study/proj"),
                Path::new("/tmp/study/proj/src/a.mjs")
            ),
            "src/a.mjs"
        );
    }

    #[test]
    fn a_ledger_that_is_not_utf8_keeps_its_rows_and_an_unreadable_one_fails() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let mut bytes = LEDGER_COLUMNS.join("\t").into_bytes();
        bytes.push(b'\n');
        bytes.extend_from_slice(b"waived-x\twaived\tlayout \xFF only\n");
        fs::create_dir_all(ledger_dir(root)).expect("ledger dir");
        fs::write(ledger_file(root), bytes).expect("ledger");
        let rows = read_ledger(root);
        assert_eq!(rows.len(), 1);
        assert!(cell(&rows[0], "property").contains('\u{FFFD}'));
        assert_eq!(read_ledger_checked(root).expect("lossy read").len(), 1);

        fs::remove_file(ledger_file(root)).expect("remove");
        fs::create_dir(ledger_file(root)).expect("a ledger that cannot be read");
        assert!(read_ledger_checked(root).is_err());
    }

    #[test]
    fn a_blank_command_is_refused_before_it_runs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut value = row(&[
            ("id", "blank"),
            ("kind", "state"),
            ("command", "   "),
            ("level", "sampled"),
        ]);
        let error = run_row(temp.path(), &mut value, Duration::from_secs(1), Utc::now())
            .expect_err("blank command");
        assert!(error.message.starts_with("the command for blank is blank"));
        assert_eq!(cell(&value, "status"), "");
    }

    #[test]
    fn mutate_gets_the_options_verify_parsed_wherever_they_were_written() {
        let args: Vec<String> = [
            "--min",
            "80",
            "--note",
            "later",
            "mutate",
            "order",
            "--json",
            "--file",
            "a.mjs",
            "--file=b.mjs",
        ]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
        let parsed = crate::args::parse(
            &args,
            &[
                ("min", true),
                ("note", true),
                ("json", false),
                ("file", true),
            ],
            true,
        )
        .expect("parses");
        let rest: Vec<&str> = parsed
            .positionals
            .iter()
            .skip(1)
            .map(String::as_str)
            .collect();
        assert_eq!(
            mutate_argv(&parsed, &rest),
            [
                "--file=a.mjs",
                "--file=b.mjs",
                "--min=80",
                "--json",
                "--",
                "order"
            ]
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<String>>()
        );
    }

    #[test]
    fn mutate_reads_options_written_before_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        let (_, _, err) = crate::cli::tests::run_in(root, &global, &["verify", "--all", "mutate"]);
        assert!(
            err.contains("the ledger holds no property with a command to measure"),
            "{err}"
        );
        let (_, _, err) = crate::cli::tests::run_in(
            root,
            &global,
            &["verify", "mutate", "order", "--note", "looks fine👍"],
        );
        assert!(err.contains("no property called order"), "{err}");
        assert!(!err.contains("Unknown option"), "{err}");
    }

    #[test]
    fn mutate_takes_root_and_refuses_all_with_a_property_id() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        write(&root.join("src/a.mjs"), "export const a = 1;\n");
        let value = row(&[
            ("id", "pay-rule"),
            ("kind", "state"),
            ("property", "an amount is positive"),
            ("covers", "./src/a.mjs"),
            ("command", "true"),
            ("level", "sampled"),
            ("status", "unchecked"),
        ]);
        write_ledger(root, &[value]).expect("ledger");

        let (_, _, err) =
            crate::cli::tests::run_in(root, &global, &["verify", "mutate", "pay-rule", "--all"]);
        assert!(
            err.contains("--all measures every property as the ledger covers it"),
            "{err}"
        );

        fs::remove_file(root.join("src/a.mjs")).expect("remove");
        let (_, _, err) = crate::cli::tests::run_in(
            root,
            &global,
            &[
                "verify",
                "mutate",
                "pay-rule",
                "--root",
                root.to_str().unwrap(),
            ],
        );
        assert!(!err.contains("Unknown option '--root'"), "{err}");
    }

    #[test]
    fn an_empty_root_discovers_the_project_like_an_absent_one() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        fs::create_dir_all(root.join(".100x")).expect("project");
        let value = row(&[
            ("id", "pay-rule"),
            ("kind", "state"),
            ("property", "an amount is positive"),
            ("covers", ""),
            ("command", "true"),
            ("level", "sampled"),
            ("status", "unchecked"),
        ]);
        write_ledger(root, &[value]).expect("ledger");
        let sub = root.join("src/sub");
        fs::create_dir_all(&sub).expect("sub");

        let (_, out, err) =
            crate::cli::tests::run_in(&sub, &global, &["verify", "status", "--root", ""]);
        assert_eq!(err, "");
        assert!(out.contains("pay-rule"), "{out}");
        assert!(!sub.join("verify/ledger.tsv").exists());
    }

    #[test]
    fn an_empty_id_on_run_and_history_means_every_row() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        let value = row(&[
            ("id", "pay-rule"),
            ("kind", "state"),
            ("property", "an amount is positive"),
            ("covers", ""),
            ("command", "true"),
            ("level", "sampled"),
            ("status", "unchecked"),
        ]);
        write_ledger(root, &[value]).expect("ledger");

        let (code, out, err) = crate::cli::tests::run_in(root, &global, &["verify", "run", ""]);
        assert_eq!(err, "");
        assert!(out.contains("pass  pay-rule"), "{out}");
        assert_eq!(code, 0);

        let mut entry = Row::new();
        entry.insert("id".to_owned(), "pay-rule".to_owned());
        entry.insert("event".to_owned(), "run".to_owned());
        entry.insert("note".to_owned(), "exit 0, 0 s".to_owned());
        entry.insert("result".to_owned(), "holds".to_owned());
        append_history(root, &entry, Utc::now()).expect("history");

        let (_, out, err) = crate::cli::tests::run_in(root, &global, &["verify", "history", ""]);
        assert_eq!(err, "");
        assert!(out.contains("pay-rule"), "{out}");
        assert!(!out.contains("(no history yet)"), "{out}");
    }

    #[test]
    fn a_missing_id_is_not_a_row_named_undefined() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        let value = row(&[
            ("id", "undefined"),
            ("kind", "state"),
            ("property", "an amount is positive"),
            ("covers", ""),
            ("command", "true"),
            ("level", "sampled"),
            ("status", "unchecked"),
        ]);
        write_ledger(root, &[value]).expect("ledger");

        let (_, _, err) = crate::cli::tests::run_in(root, &global, &["verify", "sync"]);
        assert!(err.contains("no property called undefined."), "{err}");
        let (_, _, err) =
            crate::cli::tests::run_in(root, &global, &["verify", "amend", "--property", "other"]);
        assert!(err.contains("no property called undefined."), "{err}");
        let (_, _, err) = crate::cli::tests::run_in(root, &global, &["verify", "retire"]);
        assert!(err.contains("--why must say why"), "{err}");
        let (_, _, err) = crate::cli::tests::run_in(
            root,
            &global,
            &["verify", "retire", "--why", "no longer applies"],
        );
        assert!(err.contains("no such property: undefined"), "{err}");
        assert_eq!(read_ledger(root).len(), 1);
    }

    #[test]
    fn an_empty_id_reads_as_an_absent_one_for_add_and_mutate() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        let (code, _, err) = crate::cli::tests::run_in(root, &global, &["verify", "add", ""]);
        assert_eq!(code, 1);
        assert!(err.starts_with("Usage: 100x verify add <id>"), "{err}");
        let (code, _, err) = crate::cli::tests::run_in(root, &global, &["verify", "mutate", ""]);
        assert_eq!(code, 1);
        assert!(err.starts_with("Usage: 100x verify mutate <id>"), "{err}");
    }

    #[test]
    fn an_empty_base_reads_as_no_base_in_the_gaps_message() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let global = temp.path().join("global");
        let (code, out, _) =
            crate::cli::tests::run_in(root, &global, &["verify", "gaps", "--base", ""]);
        assert_eq!(code, 0);
        assert_eq!(out.trim(), "No code files in the project.");
    }
}
