// Modified for Distill by Samuel Fajreldines, 2026.
//! CSV and TSV string cells (upstream `lib/csv.mjs`).

use std::sync::OnceLock;

use regex::Regex;

const KEY_HEADER: &str =
    r"(?i)^(?:keys?|ids?|names?|terms?|identifiers?|string[ _-]?ids?|tokens?|resname|tag)$";
const SHOWN_COLUMNS: usize = 12;

struct Cell {
    start: usize,
    end: usize,
    line: usize,
    quoted: bool,
    value: String,
}

fn detect_delimiter(source: &str) -> u8 {
    let newline = source.find('\n');
    let end = newline.unwrap_or(source.len()).min(4096);
    let bytes = source.as_bytes();
    let mut counts = [(b',', 0usize), (b'\t', 0usize), (b';', 0usize)];
    let mut quoted = false;
    for byte in &bytes[..end.min(bytes.len())] {
        if *byte == b'"' {
            quoted = !quoted;
        } else if !quoted {
            for (delimiter, count) in counts.iter_mut() {
                if *byte == *delimiter {
                    *count += 1;
                }
            }
        }
    }
    let mut best = counts[0];
    for entry in counts.iter().skip(1) {
        if entry.1 > best.1 {
            best = *entry;
        }
    }
    best.0
}

fn count_newlines(source: &str, from: usize, to: usize) -> usize {
    source.as_bytes()[from.min(to)..to.min(source.len())]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
}

fn parse_rows(source: &str, delimiter: u8) -> Result<Vec<Vec<Cell>>, String> {
    let bytes = source.as_bytes();
    let length = bytes.len();
    let mut rows = Vec::new();
    let mut i = if source.starts_with('\u{feff}') { 3 } else { 0 };
    let mut line = 1usize;
    while i < length {
        let mut row = Vec::new();
        loop {
            let mut cell = Cell {
                start: i,
                end: i,
                line,
                quoted: false,
                value: String::new(),
            };
            if bytes.get(i) == Some(&b'"') {
                cell.quoted = true;
                i += 1;
                loop {
                    let Some(close) = source[i..].find('"').map(|at| i + at) else {
                        return Err(format!("Unterminated quoted field at line {}", cell.line));
                    };
                    cell.value.push_str(&source[i..close]);
                    if bytes.get(close + 1) == Some(&b'"') {
                        cell.value.push('"');
                        i = close + 2;
                    } else {
                        i = close + 1;
                        break;
                    }
                }
                cell.end = i;
                line += count_newlines(source, cell.start, i);
                while bytes.get(i) == Some(&b' ')
                    || (delimiter != b'\t' && bytes.get(i) == Some(&b'\t'))
                {
                    i += 1;
                }
                let next = bytes.get(i).copied();
                if i < length
                    && next != Some(delimiter)
                    && next != Some(b'\n')
                    && next != Some(b'\r')
                {
                    return Err(format!(
                        "Unexpected text after a closing quote at line {line}"
                    ));
                }
            } else {
                while i < length && bytes[i] != delimiter && bytes[i] != b'\n' && bytes[i] != b'\r'
                {
                    i += 1;
                }
                cell.value = source[cell.start..i].to_owned();
                cell.end = i;
            }
            row.push(cell);
            if i >= length {
                break;
            }
            if bytes[i] == delimiter {
                i += 1;
                continue;
            }
            i += if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            line += 1;
            break;
        }
        rows.push(row);
    }
    Ok(rows)
}

fn list_columns(header: &[String]) -> String {
    let shown: Vec<String> = header
        .iter()
        .take(SHOWN_COLUMNS)
        .map(|name| format!("\"{name}\""))
        .collect();
    let shown = shown.join(", ");
    if header.len() > SHOWN_COLUMNS {
        format!("{shown} and {} more", header.len() - SHOWN_COLUMNS)
    } else {
        shown
    }
}

fn words_of(name: &str) -> Vec<String> {
    static CAMEL: OnceLock<Regex> = OnceLock::new();
    let camel = CAMEL.get_or_init(|| Regex::new(r"([a-z])([A-Z])").unwrap());
    let spaced = camel.replace_all(name, "$1 $2").to_lowercase();
    spaced
        .split(|c: char| !c.is_ascii_lowercase())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matched_header(index: usize, name: &str) -> bool {
    static HEADERS: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = HEADERS.get_or_init(|| {
        [
            r"(?i)^(?:en|eng|english)$",
            r"(?i)^(?:en|eng|english)(?:$|[^a-z])",
            r"(?i)\(en(?:[-_][a-z]{2,4})?\)$",
            r"(?i)^(?:source(?:[ _-]?(?:text|string|language))?|sourcestring|original(?:[ _-]?text)?|master|base|default|reference)$",
            r"(?i)^(?:text|string|message|msg|value|label|content|copy|caption|dialogue|dialog|sentence)$",
        ]
        .iter()
        .map(|source| Regex::new(source).unwrap())
        .collect()
    });
    match index {
        0 => patterns[0].is_match(name),
        1 => patterns[1].is_match(name) || patterns[2].is_match(name),
        2 => words_of(name)
            .iter()
            .any(|word| matches!(word.as_str(), "en" | "eng" | "english")),
        3 => patterns[3].is_match(name),
        _ => patterns[4].is_match(name),
    }
}

fn text_column(header: &[String], requested: Option<&str>) -> Result<usize, String> {
    if let Some(requested) = requested
        && !requested.is_empty()
    {
        let wanted = requested.trim();
        let lower = wanted.to_lowercase();
        let mut found = header.iter().position(|name| name.to_lowercase() == lower);
        if found.is_none()
            && wanted.chars().all(|c| c.is_ascii_digit())
            && let Ok(number) = wanted.parse::<usize>()
            && number >= 1
            && number <= header.len()
        {
            found = Some(number - 1);
        }
        return found.ok_or_else(|| {
            format!(
                "No column named \"{wanted}\". The columns are: {}",
                list_columns(header)
            )
        });
    }
    for index in 0..5 {
        if let Some(found) = header.iter().position(|name| matched_header(index, name)) {
            return Ok(found);
        }
    }
    Err(format!(
        "Cannot tell which column holds the English text. The columns are: {}. Pass --column <name> to choose one",
        list_columns(header)
    ))
}

fn key_column(header: &[String], text: usize) -> Option<usize> {
    static KEY: OnceLock<Regex> = OnceLock::new();
    let key = KEY.get_or_init(|| Regex::new(KEY_HEADER).unwrap());
    let found = header.iter().position(|name| key.is_match(name));
    let index = found.unwrap_or(0);
    (index != text).then_some(index)
}

fn needs_quotes(value: &str, delimiter: u8) -> bool {
    value.contains(delimiter as char)
        || value.chars().any(|c| matches!(c, '"' | '\r' | '\n'))
        || value != value.trim()
}

pub(crate) fn encode(value: &str, delimiter: u8, quoted: bool) -> String {
    if quoted || needs_quotes(value, delimiter) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

pub(crate) struct CsvEntry {
    pub key: String,
    pub value: String,
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub quoted: bool,
    pub delimiter: u8,
}

pub(crate) fn entries(source: &str, column: Option<&str>) -> Result<Vec<CsvEntry>, String> {
    let delimiter = detect_delimiter(source);
    let rows = parse_rows(source, delimiter)?;
    if rows.len() < 2 {
        return Ok(Vec::new());
    }
    let header: Vec<String> = rows[0]
        .iter()
        .map(|cell| cell.value.trim().to_owned())
        .collect();
    let text = text_column(&header, column)?;
    let key_at = key_column(&header, text);
    let mut entries = Vec::new();
    for (r, row) in rows.iter().enumerate().skip(1) {
        let Some(cell) = row.get(text) else {
            continue;
        };
        let key = key_at
            .and_then(|index| row.get(index))
            .map(|cell| cell.value.trim().to_owned())
            .unwrap_or_default();
        entries.push(CsvEntry {
            key: if key.is_empty() {
                format!("row {r}")
            } else {
                key
            },
            value: cell.value.clone(),
            line: cell.line,
            start: cell.start,
            end: cell.end,
            quoted: cell.quoted,
            delimiter,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_column_is_guessed_and_rows_are_keyed() {
        let entries = entries(
            "key,en,fr\nhello,\"Hi, there\",Salut\nbye,Bye,Au revoir\n",
            None,
        )
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].key, "hello");
        assert_eq!(entries[0].value, "Hi, there");
        assert_eq!(entries[0].line, 2);
    }

    #[test]
    fn column_can_be_named_or_numbered() {
        let source = "id,label,text\n1,Press,Press the button\n";
        assert_eq!(entries(source, Some("label")).unwrap()[0].value, "Press");
        assert_eq!(
            entries(source, Some("3")).unwrap()[0].value,
            "Press the button"
        );
        assert!(entries(source, Some("nope")).is_err());
    }

    #[test]
    fn a_quoted_cell_keeps_its_quotes_when_written_back() {
        assert_eq!(encode("Hi, there", b',', false), "\"Hi, there\"");
        assert_eq!(encode("Say \"hi\"", b',', false), "\"Say \"\"hi\"\"\"");
        assert_eq!(encode("Plain", b',', false), "Plain");
    }

    #[test]
    fn a_quoted_cell_ends_before_trailing_space() {
        let source = "key,en\nhello,\"Hi\" ,x\n";
        let entries = entries(source, None).unwrap();
        assert_eq!(&source[entries[0].start..entries[0].end], "\"Hi\"");
        assert_eq!(entries[0].value, "Hi");
    }

    #[test]
    fn the_delimiter_probe_stops_at_4096_bytes_without_a_newline() {
        let mut source = "a".repeat(4096);
        source.push_str(&";".repeat(944));
        assert_eq!(detect_delimiter(&source), b',');
    }
}
