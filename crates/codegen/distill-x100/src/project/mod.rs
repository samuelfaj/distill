// Modified for Distill by Samuel Fajreldines, 2026.
//! The project folder and `.100x/project.md` (upstream `lib/project.mjs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::runlog::decisions::{self, COLUMNS};
use crate::{Fail, jsonfile, paths, seal, tsv};

pub mod must_not_break;
pub mod prompt;
pub mod triggers;

/// `<root>/.100x/<parts...>`.
pub fn state_file(root: &Path, parts: &[&str]) -> PathBuf {
    let mut path = root.join(paths::PROJECT_DIR);
    for part in parts {
        path.push(part);
    }
    path
}

/// The nearest project folder at or above `from`, or a failure saying how to make one.
pub fn require_root(from: &Path, global: &Path) -> Result<PathBuf, Fail> {
    paths::find_project_root(from, global).ok_or_else(|| {
        Fail::new("No .100x folder found here. Run `100x init` in the project first.")
    })
}

/// `.100x/run.json`, upgraded from the legacy `wow` words, or `Null` when there is no file.
/// Any JSON value is read back as it is, as `JSON.parse` gives it.
pub fn read_run(root: &Path) -> Result<Value, Fail> {
    let file = state_file(root, &["run.json"]);
    match jsonfile::read_value(&file, "set the facts again with `100x run set`")? {
        None => Ok(Value::Null),
        Some(Value::Object(map)) => Ok(crate::runlog::runfile::modern(&Value::Object(map))),
        Some(other) => Ok(other),
    }
}

pub fn write_run(root: &Path, run: &Value) -> Result<(), Fail> {
    jsonfile::write(&state_file(root, &["run.json"]), run)?;
    Ok(())
}

/// `finished.json` is written by `100x finish` and nothing else.
pub fn write_finished(root: &Path, marker: &Value) -> Result<(), Fail> {
    jsonfile::write(&state_file(root, &["finished.json"]), marker)?;
    Ok(())
}

pub fn read_finished(root: &Path) -> Option<Value> {
    jsonfile::read_value(
        &state_file(root, &["finished.json"]),
        "run `100x finish` again",
    )
    .ok()
    .flatten()
}

/// The marker of the run in this folder, or `None` when that run is not finished.
pub fn finished_marker(root: &Path) -> Option<Value> {
    let run = read_run(root).ok()?;
    finished_marker_for(root, &run)
}

fn finished_marker_for(root: &Path, run: &Value) -> Option<Value> {
    let marker = read_finished(root)?;
    let marker_run_id = marker.get("runId")?.as_str()?;
    if marker_run_id.is_empty() {
        return None;
    }
    let run_id = run.get("id")?.as_str()?;
    if marker_run_id != run_id {
        return None;
    }
    if let Some(started) = run.get("startedAt").filter(|value| is_truthy(value))
        && started_at(root).as_deref() != started.as_str()
    {
        return None;
    }
    Some(marker)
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

/// A fence or a comment still open at the end of a file, with the line it opened on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unclosed {
    pub kind: &'static str,
    pub line: usize,
}

/// One pass over a project.md: the file's own text, the body a section holds, and the fenced lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    pub shape: Vec<String>,
    pub body: Vec<String>,
    pub fenced: Vec<bool>,
    pub unclosed: Option<Unclosed>,
}

/// One line of a section: its text, and whether it is the file's own (not a quotation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionLine {
    pub text: String,
    pub own: bool,
}

fn regex(slot: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    slot.get_or_init(|| Regex::new(pattern).expect("valid project.md regex"))
}

fn fence_open_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(
        &RE,
        r"^[ \t]*(?:(?:[-*+]|\d{1,9}[.)])[ \t]+)?(`{3,}|~{3,})(.*)$",
    )
}

fn fence_close_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(&RE, r"^[ \t]*(`{3,}|~{3,})[ \t]*$")
}

fn heading2_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(&RE, r"^##\s")
}

fn comment_start_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(&RE, r"^[ \t]*<!--")
}

fn ask_item_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(&RE, r"^\s*[-*]\s+\[( |x|X|~)\]\s+(.+)$")
}

fn heading_re(heading: &str) -> Regex {
    let pattern = if heading == "Moment" {
        r"(?i)^##\s+(?:Moment|Wow)\b".to_owned()
    } else {
        format!(r"(?i)^##\s+{}\b", regex::escape(heading))
    };
    Regex::new(&pattern).expect("valid heading regex")
}

/// Splits on `\r?\n`, as the upstream `LINE_BREAK` does.
fn split_lines(markdown: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let bytes = markdown.as_bytes();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            let end = if index > start && bytes[index - 1] == b'\r' {
                index - 1
            } else {
                index
            };
            lines.push(markdown[start..end].to_owned());
            start = index + 1;
        }
    }
    lines.push(markdown[start..].to_owned());
    lines
}

/// One pass over a project.md that says what each line is: the file's own text, a line of fenced code, or part of a comment.
pub fn scan(markdown: &str) -> Scan {
    let mut shape = Vec::new();
    let mut body = Vec::new();
    let mut fenced = Vec::new();
    let mut fence: Option<(char, usize, usize)> = None;
    let mut comment: Option<usize> = None;

    for (index, line) in split_lines(markdown).iter().enumerate() {
        let mut own = String::new();
        let mut text = String::new();
        let mut code = false;
        let mut rest = line.clone();
        let mut whole = true;

        loop {
            let piece = rest.clone();
            rest.clear();

            if let Some((fence_char, fence_size, fence_line)) = fence {
                code = true;
                text = piece.clone();
                if let Some(close) = fence_close_re().captures(&piece) {
                    let marker = close.get(1).map_or("", |hit| hit.as_str());
                    if marker.starts_with(fence_char) && marker.chars().count() >= fence_size {
                        fence = None;
                    }
                }
                let _ = fence_line;
            } else if comment.is_some() {
                if let Some(end) = piece.find("-->") {
                    comment = None;
                    rest = piece[end + 3..].trim().to_owned();
                }
            } else if let Some(open) = fence_open_re().captures(&piece).filter(|open| {
                let marker = open.get(1).map_or("", |hit| hit.as_str());
                let info = open.get(2).map_or("", |hit| hit.as_str());
                !(marker.starts_with('`') && info.contains('`'))
            }) {
                let marker = open.get(1).map_or("", |hit| hit.as_str());
                fence = Some((
                    marker.chars().next().expect("a fence marker is not empty"),
                    marker.chars().count(),
                    index + 1,
                ));
                code = true;
                text = piece.clone();
            } else if comment_start_re().is_match(&piece) {
                let from = piece.find("<!--").map_or(0, |at| at + 2);
                if let Some(end) = piece.find("-->").filter(|end| *end >= from) {
                    rest = piece[end + 3..].trim().to_owned();
                } else {
                    comment = Some(index + 1);
                }
            } else {
                if whole {
                    own = piece.clone();
                }
                text = piece.clone();
            }

            whole = false;
            if rest.is_empty() {
                break;
            }
        }

        shape.push(own);
        body.push(text);
        fenced.push(code);
    }

    let unclosed = fence
        .map(|(_, _, line)| Unclosed {
            kind: "fence",
            line,
        })
        .or_else(|| {
            comment.map(|line| Unclosed {
                kind: "comment",
                line,
            })
        });

    Scan {
        shape,
        body,
        fenced,
        unclosed,
    }
}

/// The `## Asks` ledger of `.100x/project.md`.
pub fn read_asks(root: &Path) -> Value {
    let file = state_file(root, &["project.md"]);
    let Ok(bytes) = fs::read(&file) else {
        return json!({ "found": false, "asks": [] });
    };
    let text = String::from_utf8_lossy(&bytes);
    let scanned = scan(&text);
    let lines = if scanned.unclosed.is_some() {
        split_lines(&text)
    } else {
        scanned.shape.clone()
    };
    let heading = heading_re("Asks");
    let Some(start) = lines.iter().position(|line| heading.is_match(line)) else {
        return json!({ "found": false, "asks": [] });
    };
    let mut asks = Vec::new();
    for line in &lines[start + 1..] {
        if heading2_re().is_match(line) {
            break;
        }
        if let Some(hit) = ask_item_re().captures(line) {
            let status = match hit.get(1).map_or("", |mark| mark.as_str()) {
                " " => "open",
                "~" => "dropped",
                _ => "done",
            };
            asks.push(json!({
                "status": status,
                "text": hit.get(2).map_or("", |text| text.as_str()).trim(),
            }));
        }
    }
    json!({ "found": true, "asks": asks })
}

/// One "## heading" of project.md as lines, with the hints taken out.
pub fn section_lines(markdown: &str, heading: &str) -> Vec<SectionLine> {
    let scanned = scan(markdown);
    let wanted = heading_re(heading);
    let Some(start) = scanned.shape.iter().position(|line| wanted.is_match(line)) else {
        return Vec::new();
    };
    let next = scanned
        .shape
        .iter()
        .enumerate()
        .find(|(at, line)| *at > start && heading2_re().is_match(line))
        .map(|(at, _)| at);
    let end = next.unwrap_or(scanned.shape.len());
    scanned.body[start + 1..end]
        .iter()
        .enumerate()
        .map(|(at, text)| SectionLine {
            text: text.clone(),
            own: !scanned.fenced[start + 1 + at],
        })
        .collect()
}

pub fn section(markdown: &str, heading: &str) -> String {
    section_lines(markdown, heading)
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

pub fn heading_count(markdown: &str, heading: &str) -> usize {
    let wanted = heading_re(heading);
    scan(markdown)
        .shape
        .iter()
        .filter(|line| wanted.is_match(line))
        .count()
}

pub fn has_section(markdown: &str, heading: &str) -> bool {
    heading_count(markdown, heading) > 0
}

fn passes_in(root: &Path, area: &str) -> Vec<String> {
    let dir = state_file(root, &[area]);
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let pass = Regex::new(r"^pass-\d+$").expect("valid pass regex");
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| pass.is_match(name))
        .collect()
}

/// Every pass that left anything behind, by number.
pub fn pass_names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = ["shots", "loops"]
        .iter()
        .flat_map(|area| passes_in(root, area))
        .collect();
    names.sort();
    names.dedup();
    names.sort_by_key(|name| name[5..].parse::<u64>().unwrap_or(0));
    names
}

const PREFERRED: &[&str] = &[
    "final",
    "pass-3",
    "pass-2",
    "pass-1",
    "must-not-break",
    "build",
    "core",
];

fn mtime_millis(metadata: &fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

fn insert_if_present(map: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), value.clone());
    }
}

/// Every screen run under `.100x/shots` with a readable matrix.
pub fn matrices(root: &Path, global: &Path) -> Vec<Value> {
    let dir = state_file(root, &["shots"]);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let label = entry.file_name().to_string_lossy().into_owned();
        let folder = dir.join(&label);
        let file = folder.join("matrix.json");
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let Ok(Value::Object(matrix)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(Value::Object(summary)) = matrix.get("summary") else {
            continue;
        };
        let Some(Value::Array(viewports)) = matrix.get("viewports") else {
            continue;
        };
        let Ok(metadata) = fs::metadata(&file) else {
            continue;
        };
        let mut row = Map::new();
        row.insert("label".to_owned(), Value::String(label));
        row.insert(
            "dir".to_owned(),
            Value::String(folder.to_string_lossy().into_owned()),
        );
        row.insert("mtime".to_owned(), json!(mtime_millis(&metadata)));
        insert_if_present(&mut row, "totals", summary.get("totals"));
        insert_if_present(&mut row, "states", summary.get("states"));
        insert_if_present(&mut row, "examined", summary.get("examined"));
        row.insert("viewports".to_owned(), json!(viewports.len()));
        insert_if_present(&mut row, "matrix", matrix.get("matrix"));
        row.insert(
            "startedAt".to_owned(),
            matrix.get("startedAt").cloned().unwrap_or(Value::Null),
        );
        row.insert(
            "target".to_owned(),
            matrix
                .get("target")
                .filter(|target| target.is_string())
                .cloned()
                .unwrap_or(Value::Null),
        );
        row.insert(
            "sealed".to_owned(),
            Value::Bool(seal::seal_state(global, &file) == seal::SealState::Ok),
        );
        out.push(Value::Object(row));
    }
    out
}

#[derive(Debug, Clone)]
struct Url {
    scheme: String,
    hostname: String,
    path: String,
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `new URL` collapses `.` and `..` in a file path, so `file:///root/../outside` is not under `root`.
fn collapse_dot_segments(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "." => {}
            ".." => {
                if out
                    .last()
                    .is_some_and(|last| !last.is_empty() && *last != "..")
                {
                    out.pop();
                } else if !absolute {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out.join("/")
}

fn parse_url(input: &str) -> Option<Url> {
    // `new URL` takes `file:/path` as well as `file:///path`; every other scheme needs the two slashes.
    let (scheme, rest) = match input.split_once("://") {
        Some(pair) => pair,
        None => {
            let (scheme, rest) = input.split_once(':')?;
            if !scheme.eq_ignore_ascii_case("file") || !rest.starts_with('/') {
                return None;
            }
            (scheme, rest)
        }
    };
    let scheme = scheme.to_ascii_lowercase();
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    if scheme == "file" {
        let (host, path) = if let Some(path) = rest.strip_prefix('/') {
            ("", format!("/{path}"))
        } else {
            match rest.split_once('/') {
                Some((host, path)) => (host, format!("/{path}")),
                None => (rest, String::new()),
            }
        };
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        // fileURLToPath reads only the path, so a trailing ?query or #hash is not part of it.
        let path = path.split(['?', '#']).next().unwrap_or("");
        return Some(Url {
            scheme,
            hostname: String::new(),
            path: collapse_dot_segments(&percent_decode(path)),
        });
    }

    // WHATWG reads a backslash as a slash in an http or https address, so it ends the host too.
    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (hostname, _port) = if host_port.starts_with('[') {
        let close = host_port.find(']')?;
        (&host_port[..=close], &host_port[close + 1..])
    } else {
        host_port.split_once(':').unwrap_or((host_port, ""))
    };
    if hostname.is_empty() {
        return None;
    }
    Some(Url {
        scheme,
        hostname: hostname.to_ascii_lowercase(),
        path: rest[authority_end..].to_owned(),
    })
}

fn on_this_network(host: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(
        &RE,
        r"(?i)^(?:10\.|192\.168\.|169\.254\.|172\.(?:1[6-9]|2\d|3[01])\.|f[cd][0-9a-f]{2}:|fe80:)",
    )
    .is_match(host)
}

fn real_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn inside_root(root: &Path, file: &Path) -> bool {
    let base = real_path(root);
    let inside = real_path(file);
    inside == base || inside.starts_with(&base)
}

fn strip_brackets(host: &str) -> &str {
    let host = host.strip_prefix('[').unwrap_or(host);
    host.strip_suffix(']').unwrap_or(host)
}

fn run_url_hosts(run: Option<&Value>) -> Vec<String> {
    let Some(run) = run else {
        return Vec::new();
    };
    let mut values = Vec::new();
    if let Some(url) = run.get("url").and_then(Value::as_str) {
        values.push(url);
    }
    if let Some(preview) = run
        .get("ship")
        .and_then(|ship| ship.get("preview"))
        .and_then(Value::as_str)
    {
        values.push(preview);
    }
    values
        .into_iter()
        .filter_map(|value| parse_url(value).map(|url| url.hostname))
        .collect()
}

/// Evidence has to come from the prototype itself: a file inside the project, a page served on this machine, or the address run.json names.
pub fn target_is_ours(root: &Path, target: &str, run: Option<&Value>) -> bool {
    if target.is_empty() {
        return false;
    }
    let Some(url) = parse_url(target) else {
        return false;
    };
    if url.scheme == "file" {
        return inside_root(root, Path::new(&url.path));
    }
    if url.scheme != "http" && url.scheme != "https" {
        return false;
    }
    let host = strip_brackets(&url.hostname);
    if matches!(host, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || on_this_network(host)
    {
        return true;
    }
    run_url_hosts(run)
        .iter()
        .any(|named| named == &url.hostname)
}

/// The scheme of `scheme:` without `//`, which `new URL` still parses.
fn scheme_of(input: &str) -> Option<String> {
    let scheme = input.split_once(':')?.0;
    let mut chars = scheme.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

/// `file` or `page`, as `new URL(address).protocol` sees it; `None` when it is not a URL.
fn url_kind(address: &str) -> Option<&'static str> {
    if let Some(url) = parse_url(address) {
        return Some(if url.scheme == "file" { "file" } else { "page" });
    }
    if address.contains("://") {
        return None;
    }
    let scheme = scheme_of(address)?;
    Some(if scheme == "file" { "file" } else { "page" })
}

/// The screens have to be of what the owner opens: a file for a file, a served page for a page.
pub fn target_matches_run(target: &str, run: Option<&Value>) -> bool {
    let kind = url_kind;
    let claimed = run
        .and_then(|run| run.get("url"))
        .and_then(Value::as_str)
        .and_then(kind);
    let seen = kind(target);
    match (claimed, seen) {
        (Some(claimed), Some(seen)) => claimed == seen,
        _ => true,
    }
}

/// The matrix a run is judged on: a preferred label, else the newest.
pub fn final_matrix(root: &Path, global: &Path) -> Option<Value> {
    let all = matrices(root, global);
    for label in PREFERRED {
        if let Some(hit) = all
            .iter()
            .find(|matrix| matrix.get("label").and_then(Value::as_str) == Some(label))
        {
            return Some(hit.clone());
        }
    }
    all.into_iter().max_by(|a, b| {
        let mtime = |value: &Value| value.get("mtime").and_then(Value::as_f64).unwrap_or(0.0);
        mtime(a)
            .partial_cmp(&mtime(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// One folder can hold several runs, one after the other: the rows since the last run start.
pub fn run_rows(root: &Path) -> Vec<tsv::Row> {
    let rows = tsv::read(&state_file(root, &["decisions.tsv"]), &COLUMNS);
    match rows.iter().rposition(decisions::is_run_start) {
        Some(from) => rows[from..].to_vec(),
        None => rows,
    }
}

/// When the run in this folder began: its first row, else the birth of project.md.
pub fn started_at(root: &Path) -> Option<String> {
    let rows = run_rows(root);
    if let Some(first) = rows.first() {
        return Some(first.get("ts").cloned().unwrap_or_default());
    }
    let metadata = fs::metadata(state_file(root, &["project.md"])).ok()?;
    let time = metadata.created().or_else(|_| metadata.modified()).ok()?;
    Some(DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Millis, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_readers_see_what_is_in_the_file_and_nothing_else() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        let text = "## Asks\n<!-- ## Asks\n- [ ] 9. hidden -->\n- [ ] 1. real\r\n- [x] 2. closed (evidence: x)\r\n\n```\n## Rules\n- [ ] 3. fenced\n```\n## Rules\n- a\r\n- b\r\n";
        std::fs::write(root.join(".100x/project.md"), text).expect("write");
        let asks = read_asks(root);
        let pairs: Vec<(String, String)> = asks["asks"]
            .as_array()
            .expect("asks")
            .iter()
            .map(|ask| {
                (
                    ask["status"].as_str().unwrap_or("").to_owned(),
                    ask["text"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                ("open".to_owned(), "1. real".to_owned()),
                ("done".to_owned(), "2. closed (evidence: x)".to_owned())
            ]
        );
        assert_eq!(section(text, "Rules"), "- a\n- b");
        assert_eq!(
            section(
                "## Rules\n  <!-- an indented hint -->\n- a\n```\ncode\n```\n",
                "Rules"
            ),
            "- a\n```\ncode\n```",
            "a hint is taken out and a quotation is kept"
        );
        assert_eq!(
            section("## Rules\n<!-- one line --> and the rest\n", "Rules"),
            "and the rest",
            "what follows a comment on its line stays"
        );
        assert_eq!(heading_count(text, "Rules"), 1);
        assert_eq!(heading_count(text, "Asks"), 1);
        let shape = scan(text);
        assert_eq!(shape.shape.len(), split_lines(text).len());
        assert_eq!(shape.unclosed, None);
    }

    #[test]
    fn a_comment_and_a_fence_hide_their_contents_and_an_unclosed_one_is_named() {
        assert_eq!(heading_count("<!-- a hint --> ## Rules\n", "Rules"), 0);
        assert_eq!(heading_count("<!-->\n## Rules\n", "Rules"), 1);
        assert_eq!(
            scan("<!-->\n## Rules\n").unclosed,
            None,
            "an empty comment closes where it opens"
        );
        assert_eq!(
            scan("a\n```\n## Rules\n").unclosed,
            Some(Unclosed {
                kind: "fence",
                line: 2
            })
        );
        assert_eq!(
            scan("a\n<!-- note\n## Rules\n").unclosed,
            Some(Unclosed {
                kind: "comment",
                line: 2
            })
        );
    }

    #[test]
    fn the_legacy_wow_heading_is_read_as_the_moment() {
        assert_eq!(
            section("## Wow\nThe first tap lights the whole screen.", "Moment"),
            "The first tap lights the whole screen."
        );
        assert!(has_section("## moment\nx", "Moment"));
    }

    #[test]
    fn asks_are_read_as_they_always_were_when_the_file_is_broken() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        std::fs::write(
            root.join(".100x/project.md"),
            "## Asks\n```\n- [ ] 1. in a fence that never closes\n",
        )
        .expect("write");
        let asks = read_asks(root);
        assert_eq!(
            asks["asks"][0]["text"],
            json!("1. in a fence that never closes")
        );
    }

    #[test]
    fn screens_of_a_page_on_this_machine_or_this_network_count_as_the_projects_own() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        for target in [
            "http://localhost:5173/",
            "http://127.0.0.1:3000/",
            "http://[::1]:8080/",
            "http://app.localhost:3000/",
            "http://192.168.1.20:5173/",
            "http://10.0.0.7:3000/",
            "http://172.20.3.4:8000/",
            "http://172.31.255.1/",
            "http://my-mac.local:3000/",
            "http://[fe80::1]:3000/",
        ] {
            assert!(target_is_ours(root, target, None), "{target}");
        }
        for target in [
            "https://example.com/",
            "http://172.32.0.1/",
            "http://172.15.0.1/",
            "http://11.0.0.1/",
            "http://192.169.1.1/",
            "http://notlocal.com/",
            "http://evil.com\\@localhost/",
            "ftp://192.168.1.1/",
        ] {
            assert!(!target_is_ours(root, target, None), "{target}");
        }
        assert!(target_is_ours(
            root,
            "https://staging.example.com/",
            Some(&json!({ "url": "https://staging.example.com/play" }))
        ));
    }

    #[test]
    fn a_file_target_is_the_projects_own_only_inside_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let inside = root.join("index.html");
        std::fs::write(&inside, "").expect("html");
        let outside = temp.path().join("outside.html");
        std::fs::write(&outside, "").expect("html");
        assert!(target_is_ours(
            &root,
            &format!("file://{}", inside.display()),
            None
        ));
        assert!(target_is_ours(
            &root,
            &format!("file:{}", inside.display()),
            None
        ));
        assert!(!target_is_ours(
            &root,
            &format!("file://{}", outside.display()),
            None
        ));
        assert!(!target_is_ours(&root, "not a url", None));
    }

    #[test]
    fn a_file_target_cannot_leave_the_project_with_dot_dots() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        // A canonical root keeps a symlinked temp folder from hiding the dot segments.
        let root = dunce::canonicalize(&root).expect("real root");
        let target = format!("file://{}/../outside/x.html", root.display());
        assert!(!target_is_ours(&root, &target, None), "{target}");
    }

    #[test]
    fn a_file_target_drops_its_query_and_hash() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        std::fs::write(root.join("index.html"), "").expect("html");
        assert!(target_is_ours(
            &root,
            &format!("file://{}/index.html#/settings", root.display()),
            None
        ));
        assert!(target_is_ours(
            &root,
            &format!("file://{}/index.html?x=1#y", root.display()),
            None
        ));
    }

    #[test]
    fn an_address_without_a_slash_slash_still_has_a_kind() {
        assert!(!target_matches_run(
            "file:///tmp/index.html",
            Some(&json!({ "url": "localhost:5173" }))
        ));
    }

    #[test]
    fn a_file_is_not_a_page_but_a_missing_address_is_not_compared() {
        assert!(!target_matches_run(
            "file:///tmp/index.html",
            Some(&json!({ "url": "http://127.0.0.1:5999/" }))
        ));
        assert!(target_matches_run(
            "http://127.0.0.1:5999/",
            Some(&json!({ "url": "http://127.0.0.1:5999/" }))
        ));
        assert!(target_matches_run(
            "file:///tmp/index.html",
            Some(&json!({}))
        ));
        assert!(target_matches_run(
            "not a url",
            Some(&json!({ "url": "http://x/" }))
        ));
    }

    #[test]
    fn a_broken_run_json_is_worded_like_node_and_any_json_value_is_read_back() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        let file = root.join(".100x/run.json");
        std::fs::write(&file, "{oops").expect("write");
        let shown = file.display();
        let expected = format!(
            "Invalid JSON in {shown}. Expected property name or '}}' in JSON at position 1 (line 1 column 2). Fix the typo, or move the file aside with `mv {shown} {shown}.bad` and set the facts again with `100x run set`."
        );
        let error = read_run(root).expect_err("broken");
        assert_eq!(error.message, expected);
        std::fs::write(&file, "null").expect("write");
        assert_eq!(read_run(root).expect("null"), Value::Null);
        std::fs::write(&file, "[1]").expect("write");
        assert_eq!(
            read_run(root).expect("array"),
            Value::Array(vec![Value::from(1)])
        );
    }

    #[test]
    fn passes_come_from_both_folders_by_number_and_the_final_matrix_wins() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        let global = temp.path().join("global");
        std::fs::create_dir_all(root.join(".100x/shots/pass-2")).expect("shots");
        std::fs::create_dir_all(root.join(".100x/shots/final")).expect("final");
        std::fs::create_dir_all(root.join(".100x/loops/pass-1")).expect("loops");
        assert_eq!(pass_names(&root), ["pass-1", "pass-2"]);
        let matrix = |broken: u64| {
            json!({
                "summary": {"totals": {"broken": broken, "weak": 0}, "states": {}, "examined": 1},
                "viewports": [{"w": 390}],
                "matrix": "all",
                "target": "http://localhost:1/"
            })
        };
        std::fs::write(
            root.join(".100x/shots/pass-2/matrix.json"),
            matrix(4).to_string(),
        )
        .expect("pass");
        std::fs::write(
            root.join(".100x/shots/final/matrix.json"),
            matrix(0).to_string(),
        )
        .expect("final");
        let all = matrices(&root, &global);
        assert_eq!(all.len(), 2);
        let pass = all
            .iter()
            .find(|matrix| matrix["label"] == json!("pass-2"))
            .expect("pass-2");
        assert_eq!(pass["viewports"], json!(1));
        assert_eq!(pass["sealed"], json!(false));
        let chosen = final_matrix(&root, &global).expect("matrix");
        assert_eq!(chosen["label"], json!("final"));
        assert_eq!(chosen["totals"]["broken"], json!(0));
    }

    #[test]
    fn run_rows_start_at_the_last_start_and_started_at_is_its_time() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        std::fs::write(
            root.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tbuild\told\twhy\tx\tok\n2026-01-02T00:00:00Z\tstart\tRun b began.\twhy\tb\tok\n2026-01-02T01:00:00Z\tbuild\tnew\twhy\tx\tok\n",
        )
        .expect("log");
        assert_eq!(run_rows(root).len(), 2);
        assert_eq!(started_at(root).as_deref(), Some("2026-01-02T00:00:00Z"));
    }

    #[test]
    fn a_finished_marker_counts_only_for_the_run_it_names() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        write_run(
            root,
            &json!({ "id": "abc", "startedAt": "2026-01-01T00:00:00Z" }),
        )
        .expect("run");
        std::fs::write(
            root.join(".100x/decisions.tsv"),
            "ts\tphase\tdecision\twhy\tevidence\tresult\n2026-01-01T00:00:00Z\tstart\tRun a began.\twhy\ta\tok\n",
        )
        .expect("log");
        write_finished(root, &json!({ "runId": "other" })).expect("marker");
        assert_eq!(finished_marker(root), None);
        write_finished(
            root,
            &json!({ "runId": "abc", "finishedAt": "2026-01-02T00:00:00Z" }),
        )
        .expect("marker");
        assert_eq!(
            finished_marker(root)
                .as_ref()
                .and_then(|marker| marker.get("runId")),
            Some(&json!("abc"))
        );
    }

    #[test]
    fn a_non_utf8_byte_in_project_md_or_finished_json_is_replaced_not_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        std::fs::write(
            root.join(".100x/project.md"),
            b"## Asks\n- [ ] 1. caf\xe9\n",
        )
        .expect("asks");
        let asks = read_asks(root);
        assert_eq!(asks["found"], json!(true));
        assert_eq!(asks["asks"][0]["text"], json!("1. caf\u{FFFD}"));
        std::fs::write(
            root.join(".100x/finished.json"),
            b"{\"runId\":\"abc\",\"note\":\"\xff\"}",
        )
        .expect("finished");
        assert_eq!(
            read_finished(root)
                .as_ref()
                .and_then(|marker| marker.get("runId")),
            Some(&json!("abc"))
        );
    }
}
