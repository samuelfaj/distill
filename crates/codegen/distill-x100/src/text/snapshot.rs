// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text begin`, `finish` and `restore` (upstream `lib/snapshot.mjs`).

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use super::check::{CheckOptions, check_rewrite};
use super::lint::{LintOptions, lint_source};
use super::{Encoding, path_error};
use crate::{Fail, jsonfile};

const ROOT: &str = ".unslop";

pub(crate) fn snapshot_error(message: impl Into<String>) -> Fail {
    Fail::code(2, message)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn stored_path(cwd: &Path, file: &str) -> String {
    let absolute = normalize(&cwd.join(file));
    let inside = absolute.strip_prefix(cwd).ok();
    match inside {
        Some(relative) if !relative.as_os_str().is_empty() => {
            relative.to_string_lossy().into_owned()
        }
        _ => {
            let raw = absolute.to_string_lossy();
            let stripped = raw.trim_start_matches(['/', '\\']);
            let escaped = stripped.replace([':', '\\', '/'], "_");
            format!("_outside/{escaped}")
        }
    }
}

fn valid_name(name: &str) -> bool {
    if name == "." || name == ".." || name.is_empty() {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn snapshot_root(cwd: &Path, name: &str) -> Result<PathBuf, Fail> {
    if !valid_name(name) {
        return Err(snapshot_error(format!(
            "\"{name}\" cannot name a snapshot. Use one word of letters, digits, dots, dashes or underscores"
        )));
    }
    Ok(cwd.join(ROOT).join(name))
}

fn read_manifest(cwd: &Path, name: &str) -> Result<Value, Fail> {
    let root = snapshot_root(cwd, name)?;
    let path = root.join("manifest.json");
    if !path.exists() {
        return Err(snapshot_error(format!(
            "no snapshot named \"{name}\". Run \"100x text begin <files>\" first"
        )));
    }
    let text = std::fs::read_to_string(&path).map_err(|_| {
        snapshot_error(format!(
            "snapshot \"{name}\" is damaged: {} is not valid JSON. Delete the .unslop/{name} folder and run \"100x text begin\" again",
            path.display()
        ))
    })?;
    serde_json::from_str(&text).map_err(|_| {
        snapshot_error(format!(
            "snapshot \"{name}\" is damaged: {} is not valid JSON. Delete the .unslop/{name} folder and run \"100x text begin\" again",
            path.display()
        ))
    })
}

fn leaves(from: &Path, to: &Path) -> bool {
    to.strip_prefix(from).is_err()
}

enum EntryError {
    Damaged(Fail),
    Failed(Fail),
}

fn open_entry(
    cwd: &Path,
    name: &str,
    entry: &Value,
    allow_outside: bool,
) -> Result<(PathBuf, PathBuf, String), EntryError> {
    let folder = snapshot_root(cwd, name)
        .map_err(EntryError::Failed)?
        .join("files");
    let stored = entry
        .get("stored")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let file = entry
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let saved = normalize(&folder.join(stored));
    let target = normalize(&cwd.join(file));
    if leaves(&folder, &saved) {
        return Err(EntryError::Damaged(snapshot_error(format!(
            "snapshot \"{name}\" is damaged: the saved copy \"{stored}\" points outside .unslop/{name}/files. Delete the .unslop/{name} folder and run \"100x text begin\" again"
        ))));
    }
    let outside = leaves(cwd, &target);
    let linked = !outside
        && target.exists()
        && dunce::canonicalize(&target).is_ok()
        && dunce::canonicalize(cwd).is_ok()
        && !dunce::canonicalize(&target)
            .unwrap()
            .starts_with(dunce::canonicalize(cwd).unwrap());
    if !allow_outside && (outside || linked) {
        return Err(EntryError::Damaged(snapshot_error(format!(
            "\"{file}\" is outside the working folder{}. If you ran \"100x text begin\" on a file there, add --allow-outside",
            if outside { "" } else { " (a link leads there)" }
        ))));
    }
    if !saved.exists() {
        return Err(EntryError::Damaged(snapshot_error(format!(
            "snapshot \"{name}\" is damaged: the saved copy of \"{file}\" is missing. Delete the .unslop/{name} folder and run \"100x text begin\" again"
        ))));
    }
    let (original, encoding) =
        super::read_text(&saved.to_string_lossy()).map_err(EntryError::Failed)?;
    let digest = sha1_hex(&counted_bytes(&original, encoding));
    let expected = entry
        .get("sha1")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if digest != expected {
        return Err(EntryError::Damaged(snapshot_error(format!(
            "the saved copy of \"{file}\" changed after \"100x text begin\", so it cannot be trusted. Delete the .unslop/{name} folder and run \"100x text begin\" again"
        ))));
    }
    Ok((saved, target, original))
}

/// The bytes upstream counts and hashes: its UTF-16 text keeps the byte order mark.
fn counted_bytes(text: &str, encoding: Encoding) -> Vec<u8> {
    if matches!(encoding, Encoding::Utf16Le | Encoding::Utf16Be) {
        format!("\u{feff}{text}").into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}

fn sha1_hex(bytes: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_length = (bytes.len() as u64).wrapping_mul(8);
    let mut message = bytes.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_be_bytes());
    for chunk in message.chunks(64) {
        let mut words = [0u32; 80];
        for (i, word) in words.iter_mut().take(16).enumerate() {
            let at = i * 4;
            *word = u32::from_be_bytes([chunk[at], chunk[at + 1], chunk[at + 2], chunk[at + 3]]);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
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
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

fn iso_now(now: chrono::DateTime<chrono::Utc>) -> String {
    now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

#[derive(Clone, Default)]
pub(crate) struct Options {
    pub profile: Option<String>,
    pub level: Option<String>,
    pub format: Option<String>,
    pub column: Option<String>,
}

pub(crate) fn begin(
    cwd: &Path,
    files: &[String],
    name: &str,
    force: bool,
    options: &Options,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Value, Fail> {
    let root = snapshot_root(cwd, name)?;
    if root.join("manifest.json").exists() && !force {
        return Err(snapshot_error(format!(
            "snapshot \"{name}\" already exists. Run \"100x text finish\" to check it, use --name for a second one, or --force to replace it (this discards the saved originals)"
        )));
    }
    let mut sources = Vec::new();
    for file in files {
        let (source, encoding) = super::read_text(&cwd.join(file).to_string_lossy())?;
        let report = lint_source(
            &source,
            &LintOptions {
                profile: options.profile.clone(),
                level: options.level.clone(),
                format: options.format.clone(),
                file: Some(file.clone()),
                column: options.column.clone(),
                ..Default::default()
            },
        )
        .map_err(|message| Fail::code(2, format!("{file}: {message}")))?;
        sources.push((file.clone(), source, encoding, report));
    }
    let root_dir = cwd.join(ROOT);
    std::fs::create_dir_all(&root_dir).map_err(|error| path_error(&root_dir, error))?;
    let ignore = root_dir.join(".gitignore");
    std::fs::write(&ignore, "*\n").map_err(|error| path_error(&ignore, error))?;
    let files_root = root.join("files");
    std::fs::create_dir_all(&files_root).map_err(|error| path_error(&files_root, error))?;
    let mut entries = Vec::new();
    for (file, source, encoding, report) in &sources {
        let stored = stored_path(cwd, file);
        let target = files_root.join(&stored);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| path_error(parent, error))?;
        }
        std::fs::copy(cwd.join(file), &target).map_err(|error| path_error(&target, error))?;
        let counted = counted_bytes(source, *encoding);
        let mut entry = Map::new();
        entry.insert("path".to_owned(), Value::String(file.clone()));
        entry.insert("stored".to_owned(), Value::String(stored));
        entry.insert(
            "bytes".to_owned(),
            Value::Number((counted.len() as u64).into()),
        );
        entry.insert("sha1".to_owned(), Value::String(sha1_hex(&counted)));
        entry.insert("profile".to_owned(), Value::String(report.profile.clone()));
        entry.insert("format".to_owned(), Value::String(report.format.clone()));
        if let Some(column) = &options.column {
            entry.insert("column".to_owned(), Value::String(column.clone()));
        }
        entry.insert(
            "words".to_owned(),
            Value::Number((report.metrics.words.0 as u64).into()),
        );
        entry.insert("slop".to_owned(), number(report.scores.slop.0));
        entry.insert(
            "slopBand".to_owned(),
            Value::String(report.scores.slop_band.clone()),
        );
        entry.insert("clarity".to_owned(), number(report.scores.clarity.0));
        entry.insert(
            "clarityBand".to_owned(),
            Value::String(report.scores.clarity_band.clone()),
        );
        entries.push(Value::Object(entry));
    }
    let mut manifest = Map::new();
    manifest.insert("version".to_owned(), Value::Number(1.into()));
    manifest.insert("name".to_owned(), Value::String(name.to_owned()));
    manifest.insert("created".to_owned(), Value::String(iso_now(now)));
    manifest.insert("files".to_owned(), Value::Array(entries.clone()));
    jsonfile::write(&root.join("manifest.json"), &Value::Object(manifest))?;
    let mut result = Map::new();
    result.insert("name".to_owned(), Value::String(name.to_owned()));
    result.insert(
        "root".to_owned(),
        Value::String(root.to_string_lossy().into_owned()),
    );
    result.insert("files".to_owned(), Value::Array(entries));
    Ok(Value::Object(result))
}

fn number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e21 {
        Value::Number((value as i64).into())
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

pub(crate) struct FinishEntry {
    pub path: String,
    pub status: &'static str,
    pub errors: Vec<super::check::Issue>,
    pub warnings: Vec<super::check::Issue>,
    pub stats: Option<super::check::Stats>,
    pub profile: Option<String>,
}

pub(crate) struct FinishReport {
    pub name: String,
    pub results: Vec<FinishEntry>,
}

impl FinishReport {
    pub fn to_value(&self) -> Value {
        let results: Vec<Value> = self
            .results
            .iter()
            .map(|entry| {
                let mut map = Map::new();
                map.insert("path".to_owned(), Value::String(entry.path.clone()));
                map.insert("status".to_owned(), Value::String(entry.status.to_owned()));
                map.insert(
                    "errors".to_owned(),
                    serde_json::to_value(&entry.errors).unwrap(),
                );
                map.insert(
                    "warnings".to_owned(),
                    serde_json::to_value(&entry.warnings).unwrap(),
                );
                map.insert(
                    "stats".to_owned(),
                    entry
                        .stats
                        .as_ref()
                        .map_or(Value::Null, |stats| serde_json::to_value(stats).unwrap()),
                );
                if let Some(profile) = &entry.profile {
                    map.insert("profile".to_owned(), Value::String(profile.clone()));
                }
                Value::Object(map)
            })
            .collect();
        let mut map = Map::new();
        map.insert("name".to_owned(), Value::String(self.name.clone()));
        map.insert("results".to_owned(), Value::Array(results));
        Value::Object(map)
    }
}

fn issue(code: &str, message: &str) -> super::check::Issue {
    super::check::Issue {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

pub(crate) fn finish(
    cwd: &Path,
    name: &str,
    allow_outside: bool,
    options: &Options,
) -> Result<FinishReport, Fail> {
    let manifest = read_manifest(cwd, name)?;
    let files = manifest
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut results = Vec::new();
    for entry in &files {
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let opened = match open_entry(cwd, name, entry, allow_outside) {
            Ok(opened) => opened,
            Err(EntryError::Failed(fail)) => return Err(fail),
            Err(EntryError::Damaged(fail)) => {
                results.push(FinishEntry {
                    path,
                    status: "FAIL",
                    errors: vec![issue("snapshot-damaged", &fail.message)],
                    warnings: Vec::new(),
                    stats: None,
                    profile: None,
                });
                continue;
            }
        };
        let (_, target, original) = opened;
        if !target.exists() {
            results.push(FinishEntry {
                path,
                status: "MISSING",
                errors: vec![issue("file-missing", "the file no longer exists")],
                warnings: Vec::new(),
                stats: None,
                profile: None,
            });
            continue;
        }
        let after = match super::read_text(&target.to_string_lossy()).map(|(text, _)| text) {
            Ok(after) => after,
            Err(error) => {
                results.push(FinishEntry {
                    path,
                    status: "FAIL",
                    errors: vec![issue("invalid-text", &error.message)],
                    warnings: Vec::new(),
                    stats: None,
                    profile: None,
                });
                continue;
            }
        };
        let entry_profile = entry
            .get("profile")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let entry_format = entry
            .get("format")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let entry_column = entry
            .get("column")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let check =
            check_rewrite(
                &original,
                &after,
                &CheckOptions {
                    profile: Some(options.profile.clone().unwrap_or_else(|| {
                        entry_profile.clone().unwrap_or_else(|| "auto".to_owned())
                    })),
                    level: options.level.clone(),
                    format: Some(
                        options
                            .format
                            .clone()
                            .or(entry_format)
                            .unwrap_or_else(|| "auto".to_owned()),
                    ),
                    column: options.column.clone().or(entry_column),
                    file: Some(path.clone()),
                    ..Default::default()
                },
            );
        let status = if check.identical {
            "UNCHANGED"
        } else if !check.ok {
            "FAIL"
        } else if !check.warnings.is_empty() {
            "WARN"
        } else {
            "PASS"
        };
        results.push(FinishEntry {
            path,
            status,
            errors: check.errors,
            warnings: check.warnings,
            stats: check.stats,
            profile: Some(check.profile),
        });
    }
    Ok(FinishReport {
        name: name.to_owned(),
        results,
    })
}

pub(crate) fn restore(
    cwd: &Path,
    target: &str,
    name: &str,
    allow_outside: bool,
) -> Result<Vec<String>, Fail> {
    let manifest = read_manifest(cwd, name)?;
    let files = manifest
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let entries: Vec<&Value> = if target == "all" {
        files.iter().collect()
    } else {
        files
            .iter()
            .filter(|entry| {
                entry.get("path").and_then(Value::as_str) == Some(target)
                    || entry
                        .get("path")
                        .and_then(Value::as_str)
                        .is_some_and(|path| {
                            normalize(&cwd.join(path)) == normalize(&cwd.join(target))
                        })
            })
            .collect()
    };
    if entries.is_empty() {
        return Err(snapshot_error(format!(
            "\"{target}\" is not in snapshot \"{name}\""
        )));
    }
    let mut opened = Vec::new();
    for entry in entries {
        opened.push((
            entry
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            open_entry(cwd, name, entry, allow_outside).map_err(|error| match error {
                EntryError::Damaged(fail) | EntryError::Failed(fail) => fail,
            })?,
        ));
    }
    for (path, (saved, file, _)) in &opened {
        let _ = path;
        std::fs::copy(saved, file).map_err(|error| path_error(Path::new(file), error))?;
    }
    Ok(opened.into_iter().map(|(path, _)| path).collect())
}

pub(crate) fn snapshot_kept(name: &str) -> String {
    format!(
        "The originals stay in .unslop/{name} (git ignores that folder). Delete it to close the snapshot."
    )
}

fn pad_end(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - length))
}

fn table(rows: &[Vec<String>]) -> Vec<String> {
    let widths: Vec<usize> = (0..rows[0].len())
        .map(|index| {
            rows.iter()
                .map(|row| row[index].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(index, cell)| {
                    if index == row.len() - 1 {
                        cell.clone()
                    } else {
                        pad_end(cell, widths[index])
                    }
                })
                .collect();
            cells.join("  ").trim_end().to_owned()
        })
        .collect()
}

fn js_number(value: f64) -> String {
    super::text::js_number(value)
}

pub(crate) fn format_begin(result: &Value) -> String {
    let files = result
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut sorted = files;
    sorted.sort_by(|a, b| {
        let left = a.get("slop").and_then(Value::as_f64).unwrap_or(0.0);
        let right = b.get("slop").and_then(Value::as_f64).unwrap_or(0.0);
        right
            .partial_cmp(&left)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut rows = vec![vec![
        "file".to_owned(),
        "profile".to_owned(),
        "words".to_owned(),
        "slop".to_owned(),
        "clarity".to_owned(),
    ]];
    for file in &sorted {
        rows.push(vec![
            file.get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            file.get("profile")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            file.get("words").map_or_else(String::new, |words| {
                js_number(words.as_f64().unwrap_or(0.0))
            }),
            format!(
                "{} {}",
                js_number(file.get("slop").and_then(Value::as_f64).unwrap_or(0.0)),
                file.get("slopBand")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
            format!(
                "{} {}",
                js_number(file.get("clarity").and_then(Value::as_f64).unwrap_or(0.0)),
                file.get("clarityBand")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
        ]);
    }
    let count = sorted.len();
    let mut lines = vec![format!(
        "Saved {count} original{} in {} (worst first):",
        if count == 1 { "" } else { "s" },
        result
            .get("root")
            .and_then(Value::as_str)
            .unwrap_or_default()
    )];
    lines.extend(table(&rows).into_iter().map(|row| format!("  {row}")));
    lines.join("\n")
}

fn change(before: usize, after: usize) -> String {
    let pct = if before == 0 {
        0
    } else {
        (((after as f64 - before as f64) / before as f64) * 100.0).round() as i64
    };
    format!(
        "{before} → {after} ({}{pct}%)",
        if pct > 0 { "+" } else { "" }
    )
}

pub(crate) fn format_finish(report: &FinishReport, max: usize, strict: bool) -> String {
    let mut rows = vec![vec![
        "file".to_owned(),
        "status".to_owned(),
        "slop".to_owned(),
        "words".to_owned(),
        "errors".to_owned(),
        "warnings".to_owned(),
    ]];
    for result in &report.results {
        let slop = result.stats.as_ref().map_or_else(
            || "-".to_owned(),
            |stats| {
                format!(
                    "{} → {}",
                    js_number(stats.slop.before.0),
                    js_number(stats.slop.after.0)
                )
            },
        );
        let words = result.stats.as_ref().map_or_else(
            || "-".to_owned(),
            |stats| change(stats.words.before, stats.words.after),
        );
        rows.push(vec![
            result.path.clone(),
            result.status.to_owned(),
            slop,
            words,
            result.errors.len().to_string(),
            result.warnings.len().to_string(),
        ]);
    }
    let mut lines = vec![format!("Snapshot \"{}\"", report.name)];
    lines.extend(table(&rows).into_iter().map(|row| format!("  {row}")));
    for result in &report.results {
        if result.errors.is_empty() && !(result.status == "WARN" && max > 0) {
            continue;
        }
        lines.push(String::new());
        lines.push(result.path.clone());
        let limit = if max == 0 { usize::MAX } else { max };
        for item in result.errors.iter().take(limit) {
            lines.push(format!("  ERROR {}: {}", item.code, item.message));
        }
        if max > 0 && result.errors.len() > max {
            lines.push(format!("  ERROR … {} more", result.errors.len() - max));
        }
        for item in result.warnings.iter().take(limit) {
            lines.push(format!("  WARN  {}: {}", item.code, item.message));
        }
        if max > 0 && result.warnings.len() > max {
            lines.push(format!("  WARN  … {} more", result.warnings.len() - max));
        }
    }
    let warned = report
        .results
        .iter()
        .filter(|result| result.status == "WARN")
        .count();
    let failed = report
        .results
        .iter()
        .any(|result| matches!(result.status, "FAIL" | "MISSING"));
    if strict && warned > 0 {
        lines.push(String::new());
        lines.push(format!(
            "FAIL under --strict: {warned} {} warnings",
            if warned == 1 {
                "file has"
            } else {
                "files have"
            }
        ));
    } else if !failed {
        lines.push(String::new());
        lines.push(format!(
            "Done. {} \"100x text restore all\" puts the originals back.",
            snapshot_kept(&report.name)
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use crate::cli::tests::run_in;
    use serde_json::{Value, json};

    use super::sha1_hex;

    #[test]
    fn finish_and_restore_read_a_utf16_snapshot() {
        let temp = tempfile::tempdir().expect("temp");
        let text = "Hello there.\n";
        let mut bytes = vec![0xff, 0xfe];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(temp.path().join("a.txt"), &bytes).expect("write");
        let (code, out, err) = run_in(temp.path(), temp.path(), &["text", "begin", "a.txt"]);
        assert_eq!(code, 0, "stdout: {out} stderr: {err}");
        let (code, out, err) = run_in(temp.path(), temp.path(), &["text", "finish"]);
        assert_eq!(code, 0, "stdout: {out} stderr: {err}");
        assert!(out.contains("UNCHANGED"), "{out}");
        std::fs::write(temp.path().join("a.txt"), "Hello there!\n").expect("edit");
        let (code, out, err) = run_in(temp.path(), temp.path(), &["text", "restore", "all"]);
        assert_eq!(code, 0, "stdout: {out} stderr: {err}");
        assert_eq!(std::fs::read(temp.path().join("a.txt")).unwrap(), bytes);
    }

    #[test]
    fn a_utf16_snapshot_counts_and_hashes_with_the_byte_order_mark() {
        let temp = tempfile::tempdir().expect("temp");
        let text = "Hello there.\n";
        let mut bytes = vec![0xff, 0xfe];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(temp.path().join("a.txt"), &bytes).expect("write");
        let (code, _, err) = run_in(temp.path(), temp.path(), &["text", "begin", "a.txt"]);
        assert_eq!(code, 0, "stderr: {err}");
        let manifest = std::fs::read_to_string(temp.path().join(".unslop/main/manifest.json"))
            .expect("manifest");
        let manifest: Value = serde_json::from_str(&manifest).expect("json");
        let entry = &manifest["files"][0];
        assert_eq!(entry["bytes"], json!(text.len() + 3));
        let mut with_mark = vec![0xef, 0xbb, 0xbf];
        with_mark.extend_from_slice(text.as_bytes());
        assert_eq!(entry["sha1"], json!(sha1_hex(&with_mark)));
    }

    #[test]
    fn finish_exits_two_when_a_saved_copy_is_not_utf8() {
        let temp = tempfile::tempdir().expect("temp");
        std::fs::write(temp.path().join("a.txt"), "Hello there.\n").expect("write");
        let (code, _, err) = run_in(temp.path(), temp.path(), &["text", "begin", "a.txt"]);
        assert_eq!(code, 0, "stderr: {err}");
        std::fs::write(temp.path().join(".unslop/main/files/a.txt"), [0x80, 0x81]).expect("damage");
        let (code, out, err) = run_in(temp.path(), temp.path(), &["text", "finish"]);
        assert_eq!(code, 2, "stdout: {out} stderr: {err}");
        assert!(err.contains("is not valid UTF-8"), "stderr: {err}");
    }

    #[test]
    fn finish_uses_the_column_begin_saved() {
        let temp = tempfile::tempdir().expect("temp");
        std::fs::write(temp.path().join("a.csv"), "k,id\nrow,Hello there.\n").expect("write");
        let (code, _, err) = run_in(
            temp.path(),
            temp.path(),
            &["text", "begin", "a.csv", "--column", "id"],
        );
        assert_eq!(code, 0, "stderr: {err}");
        std::fs::write(temp.path().join("a.csv"), "k,id\nrow,Hello there!\n").expect("edit");
        let (code, out, err) = run_in(temp.path(), temp.path(), &["text", "finish"]);
        assert_eq!(code, 0, "stdout: {out} stderr: {err}");
        assert!(out.contains("PASS"), "{out}");
    }

    #[test]
    fn a_snapshot_name_takes_ascii_word_characters_only() {
        let temp = tempfile::tempdir().expect("temp");
        std::fs::write(temp.path().join("a.md"), "hello\n").expect("write");
        let (code, _, err) = run_in(
            temp.path(),
            temp.path(),
            &["text", "begin", "a.md", "--name", "café"],
        );
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            err.contains("\"café\" cannot name a snapshot"),
            "stderr: {err}"
        );
        let (code, _, err) = run_in(
            temp.path(),
            temp.path(),
            &["text", "begin", "a.md", "--name", "a_b.c-d"],
        );
        assert_eq!(code, 0, "stderr: {err}");
    }

    #[test]
    fn begin_edit_finish_and_restore_keep_the_snapshot_layout() {
        let temp = tempfile::tempdir().expect("temp");
        let global = temp.path().join("global");
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).expect("docs");
        let file = docs.join("rate.md");
        std::fs::write(
            &file,
            "# Rate limits\n\nEach key can make 100 requests per minute. Do not retry for 90 seconds.\n",
        )
        .expect("write");

        let (code, stdout, stderr) = run_in(temp.path(), &global, &["text", "begin", "docs/"]);
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(stdout.contains("Saved 1 original"), "{stdout}");
        assert!(temp.path().join(".unslop/main/manifest.json").exists());
        assert!(temp.path().join(".unslop/main/files/docs/rate.md").exists());
        assert_eq!(
            std::fs::read_to_string(temp.path().join(".unslop/.gitignore")).unwrap(),
            "*\n"
        );

        std::fs::write(
            &file,
            "# Rate limits\n\nEach key can make 100 requests per minute. Retry after 90 seconds.\n",
        )
        .expect("edit");

        let (code, stdout, stderr) = run_in(temp.path(), &global, &["text", "finish"]);
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(stdout.contains("WARN"), "{stdout}");
        assert!(stdout.contains("negation-dropped"), "{stdout}");

        let (code, stdout, _) = run_in(temp.path(), &global, &["text", "restore", "all"]);
        assert_eq!(code, 0);
        assert!(stdout.contains("restored docs/rate.md"), "{stdout}");
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("Do not retry"),
            "original restored"
        );
    }
}
