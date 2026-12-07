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
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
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
pub fn write(path: &Path, columns: &[&str], rows: &[Row]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = columns.join("\t");
    text.push('\n');
    for row in rows {
        text.push_str(&line(columns, row));
        text.push('\n');
    }
    fs::write(path, text)
}

/// Appends one row, writing the header first when the file is new or empty.
pub fn append(path: &Path, columns: &[&str], row: &Row) -> std::io::Result<String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let fresh = fs::metadata(path).map_or(true, |meta| meta.len() == 0);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let text = line(columns, row);
    if fresh {
        writeln!(file, "{}", columns.join("\t"))?;
    }
    writeln!(file, "{text}")?;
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
    fn timestamp_has_no_millis() {
        let now = DateTime::parse_from_rfc3339("2026-12-06T10:49:31.123Z")
            .expect("time")
            .with_timezone(&Utc);
        assert_eq!(timestamp(now), "2026-12-06T10:49:31Z");
    }
}
