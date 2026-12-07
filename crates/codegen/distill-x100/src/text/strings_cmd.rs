// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text strings`: export the editable strings of a file (upstream
//! `lib/strings.mjs` and `runStrings`).

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::json_source;
use super::profiles::structured_format;
use super::report::counted;
use super::structured::parse_structured;
use super::text::js_number;
use crate::{CmdResult, Ctx, Fail, args};

pub(crate) const STRING_FILES: &str =
    "json, properties, .strings, csv, tsv, Android strings.xml and one-string-per-line files";
const MARKUP_DOCUMENT: &str = r"(?i)\.(?:md|mdx|markdown|rst|adoc)$";

pub(crate) struct ListedString {
    pub key: String,
    pub value: String,
    pub text: String,
}

pub(crate) struct Listed {
    pub total: usize,
    pub editable: Vec<ListedString>,
    pub note: Option<String>,
}

pub(crate) fn strings_format(file: &str, requested: Option<&str>, source: &str) -> String {
    if let Some(requested) = requested
        && requested != "auto"
    {
        return requested.to_owned();
    }
    structured_format(Some(file), source)
        .unwrap_or("lines")
        .to_owned()
}

pub(crate) fn markup_document(file: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(MARKUP_DOCUMENT).unwrap())
        .is_match(file)
}

fn line_entries(source: &str) -> Vec<ListedString> {
    source
        .split('\n')
        .enumerate()
        .map(|(index, raw)| {
            let value = raw.trim_end_matches('\r').to_owned();
            ListedString {
                key: format!("line {}", index + 1),
                text: value.clone(),
                value,
            }
        })
        .filter(|entry| !entry.value.trim().is_empty())
        .collect()
}

pub(crate) fn list_strings(
    source: &str,
    format: &str,
    all_strings: bool,
    column: Option<&str>,
) -> Result<Listed, String> {
    if format == "lines" {
        let entries = line_entries(source);
        let total = entries.len();
        return Ok(Listed {
            total,
            editable: entries,
            note: None,
        });
    }
    let entries = parse_structured(source, format, column)?;
    let total = entries.len();
    let editable: Vec<ListedString> = entries
        .into_iter()
        .filter(|entry| {
            all_strings || (!entry.locked && json_source::looks_translatable(&entry.text))
        })
        .map(|entry| ListedString {
            key: entry.key,
            value: entry.value,
            text: entry.text,
        })
        .collect();
    let note = if format == "json" && editable.is_empty() {
        json_source::parse_json_strings(source)
            .ok()
            .and_then(|strings| json_source::catalog_note(&strings))
    } else {
        None
    };
    Ok(Listed {
        total,
        editable,
        note,
    })
}

fn number_flag(value: &str, name: &str, min: f64) -> Result<f64, Fail> {
    match super::parse_number(value) {
        Some(number) if number.is_finite() && number >= min => Ok(number),
        _ => Err(Fail::code(
            2,
            format!("--{name} must be a number of at least {}", js_number(min)),
        )),
    }
}

const STRINGS_HELP: &str = r#"100x text strings: Export the editable strings of a file as JSON (key to text).

Usage
  100x text strings <file>

Options
  --format <name>    auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>    csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings      also use strings that look like code, paths or ids
  --offset <n>       start at this string
  --limit <n>        list this many strings
  --out <file>       write the strings to a file
  -h, --help         show this help

Example
  100x text strings en.json --out edits.json

Exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

pub(crate) fn run_strings(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(STRINGS_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[
        ("format", true),
        ("column", true),
        ("all-strings", false),
        ("offset", true),
        ("limit", true),
        ("out", true),
    ];
    let parsed = super::parse_command("strings", argv, OPTIONS)?;
    super::check_stdin_twice("strings", &parsed.positionals)?;
    if parsed.positionals.len() != 1 {
        return Err(Fail::code(2, "strings needs one file"));
    }
    let file = parsed.positionals[0].clone();
    let source = super::read_source(&file)?;
    let format = strings_format(&file, parsed.value("format"), &source);
    if format == "prose" {
        return Err(Fail::code(
            2,
            format!("strings works on {STRING_FILES}. Use --format lines for a text list"),
        ));
    }
    if format == "lines" && parsed.value("format").is_none() && markup_document(&file) {
        return Err(Fail::code(
            2,
            format!(
                "{file} is a document, not a set of strings. Use \"lint\" or \"check\" for prose, or add --format lines to treat each line as a string"
            ),
        ));
    }
    let column = parsed.value("column");
    let listed = list_strings(&source, &format, parsed.flag("all-strings"), column)
        .map_err(|message| Fail::code(2, format!("{file}: {message}")))?;
    let offset = match parsed.value("offset") {
        Some(value) => number_flag(value, "offset", 0.0)? as usize,
        None => 0,
    };
    let limit = match parsed.value("limit") {
        Some(value) => number_flag(value, "limit", 0.0)? as usize,
        None => listed.editable.len(),
    };
    let end = offset.saturating_add(limit).min(listed.editable.len());
    let start = offset.min(listed.editable.len());
    let part = &listed.editable[start..end];
    let mut object = Map::new();
    for entry in part {
        object.insert(entry.key.clone(), Value::String(entry.value.clone()));
    }
    let body = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(object))
            .map_err(|error| Fail::new(error.to_string()))?
    );
    let range = if part.len() < listed.editable.len() {
        format!(
            " ({} to {} of {})",
            offset.saturating_add(1),
            offset.saturating_add(part.len()),
            listed.editable.len()
        )
    } else {
        String::new()
    };
    let summary = format!(
        "{}{range}; {} others look like code, paths or ids and are left out",
        counted(part.len(), "string"),
        listed.total - listed.editable.len()
    );
    if let Some(out) = parsed.value("out") {
        std::fs::write(out, body).map_err(|error| super::path_error(Path::new(out), error))?;
        ctx.say(format!("wrote {out}: {summary}"));
        if let Some(note) = &listed.note {
            ctx.say(format!("note: {note}"));
        }
    } else {
        ctx.print(body);
        ctx.warn(summary);
        if let Some(note) = &listed.note {
            ctx.warn(format!("note: {note}"));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use crate::cli::tests::run_in;

    #[test]
    fn a_failed_write_exits_two_with_the_upstream_words() {
        let temp = tempfile::tempdir().expect("temp");
        let file = temp.path().join("en.json");
        std::fs::write(&file, "{\"greeting\":\"Hello\"}\n").expect("write");
        let out = temp.path().join("missing/en.json");
        let (code, _, err) = run_in(
            temp.path(),
            temp.path(),
            &[
                "text",
                "strings",
                file.to_str().expect("path"),
                "--out",
                out.to_str().expect("path"),
            ],
        );
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            err.contains(&format!("no such file: {}", out.display())),
            "stderr: {err}"
        );
    }

    #[test]
    fn a_huge_offset_lists_no_strings_instead_of_panicking() {
        let temp = tempfile::tempdir().expect("temp");
        let file = temp.path().join("en.json");
        std::fs::write(&file, "{\"greeting\":\"Hello\"}\n").expect("write");
        let file = file.to_str().expect("path");
        let (code, out, err) = run_in(
            temp.path(),
            temp.path(),
            &["text", "strings", file, "--offset", "1e30", "--limit", "1"],
        );
        assert_eq!(code, 0, "stdout: {out} stderr: {err}");
        assert_eq!(out.trim(), "{}", "{out}");
        assert!(err.contains("0 strings"), "{err}");
    }
}
