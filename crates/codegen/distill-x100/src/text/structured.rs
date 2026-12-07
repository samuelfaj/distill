// Modified for Distill by Samuel Fajreldines, 2026.
//! Reading and writing the strings inside structured files (upstream
//! `lib/structured.mjs`): JSON, properties, Apple `.strings`, CSV and Android XML.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

use super::csv;
use super::json_source;
use super::xml;

#[derive(Clone, Debug)]
pub(crate) enum Encode {
    Json,
    Property { unicode: bool },
    Strings,
    Csv { delimiter: u8, quoted: bool },
    Xml,
}

impl Encode {
    pub(crate) fn encode(&self, value: &str) -> String {
        match self {
            Encode::Json => serde_json::to_string(value).unwrap_or_default(),
            Encode::Property { unicode } => encode_property(value, *unicode),
            Encode::Strings => encode_strings(value),
            Encode::Csv { delimiter, quoted } => csv::encode(value, *delimiter, *quoted),
            Encode::Xml => value.to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub key: String,
    pub value: String,
    pub text: String,
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub locked: bool,
    pub encode: Encode,
}

pub(crate) const ENTRY_FORMATS: &[&str] = &["json", "kv", "csv", "xml"];

pub(crate) fn is_entry_format(format: &str) -> bool {
    ENTRY_FORMATS.contains(&format)
}

pub(crate) fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

pub(crate) fn line_at(starts: &[usize], offset: usize) -> usize {
    let index = starts.partition_point(|start| *start <= offset);
    index.max(1)
}

fn unique_keys(entries: &mut [Entry]) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for entry in entries.iter_mut() {
        let count = seen.entry(entry.key.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            entry.key = format!("{}#{count}", entry.key);
        }
    }
}

fn json_entries(source: &str) -> Result<Vec<Entry>, String> {
    let strings = json_source::parse_json_strings(source)?;
    let mut entries: Vec<Entry> = strings
        .into_iter()
        .filter(|entry| !entry.meta)
        .map(|entry| {
            let key = json_source::entry_key(&entry);
            Entry {
                key,
                value: entry.value.clone(),
                text: entry.value,
                line: entry.line,
                start: entry.start,
                end: entry.end,
                locked: false,
                encode: Encode::Json,
            }
        })
        .collect();
    unique_keys(&mut entries);
    Ok(entries)
}

const PROPERTY_ESCAPES: &[(char, &str)] = &[('n', "\n"), ('t', "\t"), ('r', "\r"), ('f', "\u{c}")];

fn decode_property(text: &str) -> String {
    static ESCAPE: OnceLock<Regex> = OnceLock::new();
    let escape = ESCAPE.get_or_init(|| Regex::new(r"\\u([0-9a-fA-F]{4})|\\(.)").unwrap());
    let mut units: Vec<u16> = Vec::new();
    let mut cursor = 0usize;
    for caps in escape.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        units.extend(text[cursor..whole.start()].encode_utf16());
        if let Some(hex) = caps.get(1) {
            if let Ok(code) = u16::from_str_radix(hex.as_str(), 16) {
                units.push(code);
            }
        } else if let Some(ch) = caps.get(2) {
            let value = ch.as_str().chars().next().unwrap();
            if let Some((_, decoded)) = PROPERTY_ESCAPES.iter().find(|(key, _)| *key == value) {
                units.extend(decoded.encode_utf16());
            } else {
                let mut buffer = [0u16; 2];
                units.extend_from_slice(value.encode_utf16(&mut buffer));
            }
        }
        cursor = whole.end();
    }
    units.extend(text[cursor..].encode_utf16());
    String::from_utf16_lossy(&units)
}

fn ends_with_odd_backslashes(text: &str) -> bool {
    text.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1
}

fn encode_property(value: &str, unicode: bool) -> String {
    let mut out = value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    if let Some(first) = out.chars().next()
        && first.is_whitespace()
    {
        let rest: String = out.chars().skip(1).collect();
        out = format!("\\{first}{rest}");
    }
    if unicode {
        let mut escaped = String::new();
        for unit in out.encode_utf16() {
            if unit <= 0x7f {
                escaped.push(char::from_u32(unit as u32).unwrap());
            } else {
                escaped.push_str(&format!("\\u{unit:04x}"));
            }
        }
        out = escaped;
    }
    out
}

fn property_entries(source: &str) -> Vec<Entry> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    static UNICODE: OnceLock<Regex> = OnceLock::new();
    let pattern = LINE
        .get_or_init(|| Regex::new(r"^\s*((?:\\.|[^=:\s\\])+)(?:\s*[=:]\s*|\s+)(.*)$").unwrap());
    let unicode = UNICODE
        .get_or_init(|| Regex::new(r"\\u[0-9a-fA-F]{4}").unwrap())
        .is_match(source);
    let starts = line_starts(source);
    let raw_lines: Vec<&str> = source.split('\n').collect();
    let mut entries = Vec::new();
    let mut i = 0usize;
    let mut offset = 0usize;
    while i < raw_lines.len() {
        let line_start = offset;
        let first_line = i + 1;
        offset += raw_lines[i].len() + 1;
        let line = raw_lines[i].trim_end_matches('\r');
        if line.trim().is_empty()
            || line
                .trim_start_matches(char::is_whitespace)
                .chars()
                .next()
                .is_some_and(|c| c == '#' || c == '!')
        {
            i += 1;
            continue;
        }
        let Some(caps) = pattern.captures(line) else {
            i += 1;
            continue;
        };
        let value_match = caps.get(2).unwrap();
        let start = line_start + line.len() - value_match.as_str().len();
        let mut parts = vec![value_match.as_str().to_owned()];
        let mut end = line_start + line.len();
        while ends_with_odd_backslashes(parts.last().unwrap()) && i + 1 < raw_lines.len() {
            if let Some(last) = parts.last_mut() {
                last.pop();
            }
            i += 1;
            let next = raw_lines[i].trim_end_matches('\r');
            parts.push(next.trim_start_matches(char::is_whitespace).to_owned());
            end = offset + next.len();
            offset += raw_lines[i].len() + 1;
        }
        let value = decode_property(&parts.join(""));
        entries.push(Entry {
            key: decode_property(caps.get(1).unwrap().as_str()),
            value: value.clone(),
            text: value,
            line: line_at(&starts, start).max(first_line),
            start,
            end,
            locked: false,
            encode: Encode::Property { unicode },
        });
        i += 1;
    }
    entries
}

fn scan_comments(source: &str) -> (String, Vec<String>) {
    let bytes = source.as_bytes();
    let mut masked = bytes.to_vec();
    let mut comments = Vec::new();
    let mut i = 0usize;
    let mutate = |masked: &mut [u8], from: usize, to: usize| {
        for byte in &mut masked[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let Some(close) = source[i + 2..].find("*/").map(|at| i + 2 + at) else {
                break;
            };
            comments.push(source[i..close + 2].trim().to_owned());
            mutate(&mut masked, i, close + 2);
            i = close + 2;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = source[i..].find('\n').map_or(source.len(), |at| i + at);
            comments.push(source[i..end].trim().to_owned());
            mutate(&mut masked, i, end);
            i = end;
        } else {
            i += 1;
        }
    }
    (String::from_utf8_lossy(&masked).into_owned(), comments)
}

fn escaped(text: &str, pattern: &str, escapes: &[(char, &str)]) -> String {
    let re = Regex::new(pattern).unwrap();
    let mut units: Vec<u16> = Vec::new();
    let mut cursor = 0usize;
    for caps in re.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        units.extend(text[cursor..whole.start()].encode_utf16());
        if let Some(hex) = caps.get(1) {
            if let Ok(code) = u16::from_str_radix(hex.as_str(), 16) {
                units.push(code);
            }
        } else if let Some(ch) = caps.get(2) {
            let value = ch.as_str().chars().next().unwrap();
            if let Some((_, decoded)) = escapes.iter().find(|(key, _)| *key == value) {
                units.extend(decoded.encode_utf16());
            } else {
                let mut buffer = [0u16; 2];
                units.extend_from_slice(value.encode_utf16(&mut buffer));
            }
        }
        cursor = whole.end();
    }
    units.extend(text[cursor..].encode_utf16());
    String::from_utf16_lossy(&units)
}

const STRINGS_ESCAPES: &[(char, &str)] = &[
    ('n', "\n"),
    ('t', "\t"),
    ('r', "\r"),
    ('"', "\""),
    ('\\', "\\"),
];

fn decode_strings(text: &str) -> String {
    escaped(text, r"\\[uU]([0-9a-fA-F]{4})|\\(.)", STRINGS_ESCAPES)
}

fn encode_strings(value: &str) -> String {
    let out = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{out}\"")
}

pub(crate) fn strings_syntax(source: &str) -> bool {
    static SYNTAX: OnceLock<Regex> = OnceLock::new();
    SYNTAX
        .get_or_init(|| Regex::new(r#"(?m)^[ \t]*"(?:[^"\\]|\\.)*"\s*=\s*""#).unwrap())
        .is_match(source)
}

fn strings_entries(source: &str) -> Vec<Entry> {
    static ENTRY: OnceLock<Regex> = OnceLock::new();
    let (masked, _) = scan_comments(source);
    let starts = line_starts(source);
    let pattern = ENTRY.get_or_init(|| {
        Regex::new(r#""((?:[^"\\]|\\.)*)"\s*=\s*"((?:[^"\\]|\\.)*)"\s*;"#).unwrap()
    });
    let mut entries = Vec::new();
    for caps in pattern.captures_iter(&masked) {
        let value = caps.get(2).unwrap();
        let value_start = value.start();
        entries.push(Entry {
            key: decode_strings(caps.get(1).unwrap().as_str()),
            value: decode_strings(value.as_str()),
            text: String::new(),
            line: line_at(&starts, value_start),
            start: value_start - 1,
            end: value.end() + 1,
            locked: false,
            encode: Encode::Strings,
        });
    }
    for entry in entries.iter_mut() {
        entry.text = entry.value.clone();
    }
    entries
}

/// The comment lines of a properties or `.strings` file, sorted.
pub(crate) fn kv_comments(source: &str) -> Vec<String> {
    let mut found = if strings_syntax(source) {
        scan_comments(source).1
    } else {
        static COMMENT: OnceLock<Regex> = OnceLock::new();
        COMMENT
            .get_or_init(|| Regex::new(r"(?m)^[ \t]*[#!].*$").unwrap())
            .find_iter(source)
            .map(|m| m.as_str().trim().to_owned())
            .collect()
    };
    found.sort();
    found
}

pub(crate) fn parse_structured(
    source: &str,
    format: &str,
    column: Option<&str>,
) -> Result<Vec<Entry>, String> {
    match format {
        "json" => json_entries(source),
        "kv" => {
            let mut entries = if strings_syntax(source) {
                strings_entries(source)
            } else {
                property_entries(source)
            };
            unique_keys(&mut entries);
            Ok(entries)
        }
        "csv" => {
            let mut entries: Vec<Entry> = csv::entries(source, column)?
                .into_iter()
                .map(|entry| Entry {
                    key: entry.key,
                    value: entry.value.clone(),
                    text: entry.value,
                    line: entry.line,
                    start: entry.start,
                    end: entry.end,
                    locked: false,
                    encode: Encode::Csv {
                        delimiter: entry.delimiter,
                        quoted: entry.quoted,
                    },
                })
                .collect();
            unique_keys(&mut entries);
            Ok(entries)
        }
        "xml" => {
            let mut entries: Vec<Entry> = xml::android_entries(source)?
                .into_iter()
                .map(|entry| Entry {
                    key: entry.key,
                    value: entry.value.clone(),
                    text: entry.text,
                    line: entry.line,
                    start: entry.start,
                    end: entry.end,
                    locked: entry.locked,
                    encode: Encode::Xml,
                })
                .collect();
            unique_keys(&mut entries);
            Ok(entries)
        }
        other => Err(format!("Unknown structured format \"{other}\"")),
    }
}

pub(crate) fn skeleton_of(source: &str, entries: &[Entry]) -> String {
    let mut rest = String::new();
    let mut at = 0usize;
    for entry in entries {
        if entry.start <= source.len() && entry.start >= at {
            rest.push_str(&source[at..entry.start]);
        }
        at = entry.end;
    }
    if at <= source.len() {
        rest.push_str(&source[at..]);
    }
    rest.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end()
        .to_owned()
}

pub(crate) fn apply_structured(
    source: &str,
    format: &str,
    replacements: &[(String, String)],
    column: Option<&str>,
) -> Result<String, String> {
    let entries = parse_structured(source, format, column)?;
    let by_key: HashMap<&str, &Entry> = entries
        .iter()
        .map(|entry| (entry.key.as_str(), entry))
        .collect();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (key, value) in replacements {
        let Some(entry) = by_key.get(key.as_str()) else {
            return Err(format!("No string at key \"{key}\""));
        };
        if entry.value != *value {
            edits.push((entry.start, entry.end, entry.encode.encode(value)));
        }
    }
    edits.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = source.to_owned();
    for (start, end, text) in edits {
        out.replace_range(start..end, &text);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_files_do_not_decode_a_form_feed_escape() {
        assert_eq!(decode_strings("a\\fb"), "afb");
        assert_eq!(decode_strings("a\\\"b"), "a\"b");
        assert_eq!(decode_strings("a\\\\b"), "a\\b");
    }

    #[test]
    fn json_entries_carry_keys_and_values() {
        let entries = parse_structured(r#"{"a": "Hello there", "b": "x"}"#, "json", None).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].key, "a");
        assert_eq!(entries[0].text, "Hello there");
    }

    #[test]
    fn properties_and_strings_files_are_read() {
        let properties = parse_structured("a = Hello there\nb: Bye now\n", "kv", None).unwrap();
        assert_eq!(properties[0].key, "a");
        assert_eq!(properties[0].value, "Hello there");
        let strings = parse_structured("\"a\" = \"Hello there\";\n", "kv", None).unwrap();
        assert_eq!(strings[0].key, "a");
        assert_eq!(strings[0].start, 6);
    }

    #[test]
    fn applying_keeps_the_rest_of_the_file() {
        let source = "{\n  \"a\": \"Hello there\"\n}\n";
        let out =
            apply_structured(source, "json", &[("a".to_owned(), "Hi!".to_owned())], None).unwrap();
        assert_eq!(out, "{\n  \"a\": \"Hi!\"\n}\n");
        assert!(
            apply_structured(source, "json", &[("z".to_owned(), "x".to_owned())], None).is_err()
        );
    }

    #[test]
    fn property_escapes_round_trip() {
        let source = "a = line\\nnext\n";
        let entries = parse_structured(source, "kv", None).unwrap();
        assert_eq!(entries[0].value, "line\nnext");
        assert_eq!(entries[0].encode.encode("line\nnext"), "line\\nnext");
    }

    #[test]
    fn skeleton_removes_the_values() {
        let source = "{ \"a\": \"one\", \"b\": \"two\" }";
        let entries = parse_structured(source, "json", None).unwrap();
        assert_eq!(skeleton_of(source, &entries), "{ \"a\": , \"b\":  }");
    }
}
