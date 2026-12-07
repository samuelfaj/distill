// Modified for Distill by Samuel Fajreldines, 2026.
//! Tab-separated files with a header row: the decisions log, the proof ledger
//! and its history. Cells are flattened to one line, and a cell that a
//! spreadsheet would read as a formula gets a leading `'`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};

/// One row by column name. Every column of the file is present.
pub type Row = BTreeMap<String, String>;

/// A value as one safe cell.
pub fn cell(value: &str) -> String {
    let flat = value
        .split(['\t', '\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let flat = flat.trim();
    if flat.starts_with(['=', '+', '-', '@']) {
        format!("'{flat}")
    } else {
        flat.to_owned()
    }
}

/// UTC ISO time without milliseconds, `2026-12-06T10:49:31Z`.
pub fn timestamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The rows of `path` after the header, each with every column of `columns`.
pub fn read(path: &Path, columns: &[&str]) -> Vec<Row> {
    // Upstream reads the file as UTF-8 and keeps every row, replacing a byte
    // that is not UTF-8, so one hand-edited byte does not hide the log.
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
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

fn line(columns: &[&str], row: &Row) -> String {
    columns
        .iter()
        .map(|name| cell(row.get(*name).map_or("", String::as_str)))
        .collect::<Vec<_>>()
        .join("\t")
}

/// Writes the header and every row, replacing the file.
pub fn write(path: &Path, columns: &[&str], rows: &[Row]) -> Result<(), crate::Fail> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| crate::Fail::at(path, error))?;
    }
    let mut text = columns.join("\t");
    text.push('\n');
    for row in rows {
        text.push_str(&line(columns, row));
        text.push('\n');
    }
    fs::write(path, text).map_err(|error| crate::Fail::at(path, error))
}

/// Appends one row, writing the header first when the file is new or empty.
pub fn append(path: &Path, columns: &[&str], row: &Row) -> Result<String, crate::Fail> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| crate::Fail::at(path, error))?;
    }
    let fresh = fs::metadata(path).map_or(true, |meta| meta.len() == 0);
    let text = line(columns, row);
    let mut whole = String::new();
    if fresh {
        whole.push_str(&columns.join("\t"));
        whole.push('\n');
    }
    whole.push_str(&text);
    whole.push('\n');
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| crate::Fail::at(path, error))?;
    file.write_all(whole.as_bytes())
        .map_err(|error| crate::Fail::at(path, error))?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_flat_and_formula_safe() {
        assert_eq!(cell(" a\tb\nc "), "a b c");
        assert_eq!(cell("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(cell("-3"), "'-3");
    }

    #[test]
    fn round_trip_with_a_short_row() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("x/log.tsv");
        let columns = ["a", "b"];
        let row: Row = [("a".to_owned(), "1".to_owned())].into_iter().collect();
        append(&path, &columns, &row).expect("append");
        append(&path, &columns, &row).expect("append");
        let rows = read(&path, &columns);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("b").map(String::as_str), Some(""));
        assert_eq!(
            fs::read_to_string(&path).expect("read").lines().next(),
            Some("a\tb")
        );
    }

    #[test]
    fn a_byte_that_is_not_utf8_keeps_the_rows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("log.tsv");
        fs::write(&path, b"a\tb\n1\tcaf\xe9\n").expect("write");
        let rows = read(&path, &["a", "b"]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("a").map(String::as_str), Some("1"));
        assert_eq!(rows[0].get("b").map(String::as_str), Some("caf\u{fffd}"));
    }

    #[test]
    fn concurrent_appends_keep_one_column_count_per_line() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("log.tsv");
        let columns = ["a", "b"];
        let seed: Row = [("a".to_owned(), "seed".to_owned())].into_iter().collect();
        append(&path, &columns, &seed).expect("header");
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let path = path.clone();
                scope.spawn(move || {
                    for row in 0..20 {
                        let row: Row = [
                            ("a".to_owned(), format!("{thread}-{row}")),
                            ("b".to_owned(), "x".repeat(300)),
                        ]
                        .into_iter()
                        .collect();
                        append(&path, &columns, &row).expect("append");
                    }
                });
            }
        });
        let text = fs::read_to_string(&path).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1 + 1 + 8 * 20);
        for line in &lines[1..] {
            assert_eq!(line.split('\t').count(), 2, "{line:?}");
        }
        assert_eq!(read(&path, &columns).len(), 1 + 8 * 20);
    }

    #[test]
    fn timestamp_has_no_millis() {
        let now = DateTime::parse_from_rfc3339("2026-12-06T10:49:31.123Z")
            .expect("time")
            .with_timezone(&Utc);
        assert_eq!(timestamp(now), "2026-12-06T10:49:31Z");
    }
}
