// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text apply`: put edited strings back and check them (upstream
//! `lib/strings.mjs` `applyEdits` and `runApply`).

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::check::{CheckOptions, check_rewrite, format_check};
use super::report::counted;
use super::strings_cmd::{STRING_FILES, strings_format};
use super::structured::apply_structured;
use crate::text::js_number;
use crate::{CmdResult, Ctx, Fail, args};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

fn usage(message: impl Into<String>) -> Fail {
    Fail::code(2, message)
}

fn read_text(path: &str) -> Result<(String, Encoding), Fail> {
    let name = if path == "-" { "stdin" } else { path };
    if path != "-" && std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(usage(format!(
            "{name} is a folder. Name one file, or use \"100x text begin {name}\" and \"100x text finish\" to check every file in it"
        )));
    }
    let bytes = if path == "-" {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes).map_err(Fail::from)?;
        bytes
    } else {
        std::fs::read(path).map_err(Fail::from)?
    };
    let order = match bytes.first() {
        Some(0xff) if bytes.get(1) == Some(&0xfe) => Some(Encoding::Utf16Le),
        Some(0xfe) if bytes.get(1) == Some(&0xff) => Some(Encoding::Utf16Be),
        _ => None,
    };
    if let Some(encoding) = order {
        let mut units = Vec::with_capacity(bytes.len() / 2);
        let body = &bytes[2..];
        if body.len() % 2 != 0 {
            return Err(usage(format!(
                "{name} starts like UTF-16 text but is not valid UTF-16. Convert it first, for example: iconv -f UTF-16 -t UTF-8 {name}"
            )));
        }
        for pair in body.chunks(2) {
            let value = if encoding == Encoding::Utf16Be {
                u16::from_be_bytes([pair[0], pair[1]])
            } else {
                u16::from_le_bytes([pair[0], pair[1]])
            };
            units.push(value);
        }
        return String::from_utf16(&units)
            .map(|text| (text, encoding))
            .map_err(|_| {
                usage(format!(
                    "{name} starts like UTF-16 text but is not valid UTF-16. Convert it first, for example: iconv -f UTF-16 -t UTF-8 {name}"
                ))
            });
    }
    if bytes.contains(&0) {
        return Err(usage(format!(
            "{name} looks like a binary file: it contains NUL bytes. Convert UTF-16 text without a byte order mark to UTF-8 first"
        )));
    }
    String::from_utf8(bytes).map(|text| (text, Encoding::Utf8)).map_err(|_| {
        usage(format!(
            "{name} is not valid UTF-8, and a rewrite would corrupt it. Convert it first, for example: iconv -f latin1 -t utf-8 {name}"
        ))
    })
}

fn encode_text(text: &str, encoding: Encoding) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let mut bytes = if encoding == Encoding::Utf16Be {
                vec![0xfe, 0xff]
            } else {
                vec![0xff, 0xfe]
            };
            for unit in text.encode_utf16() {
                match encoding {
                    Encoding::Utf16Be => bytes.extend_from_slice(&unit.to_be_bytes()),
                    _ => bytes.extend_from_slice(&unit.to_le_bytes()),
                }
            }
            bytes
        }
    }
}

fn apply_edits(
    source: &str,
    format: &str,
    edits: &[(String, String)],
    column: Option<&str>,
) -> Result<String, String> {
    if format != "lines" {
        return apply_structured(source, format, edits, column);
    }
    static LINE: OnceLock<Regex> = OnceLock::new();
    let pattern = LINE.get_or_init(|| Regex::new(r"^line ((?-u:\d)+)$").unwrap());
    let mut lines: Vec<String> = source.split('\n').map(str::to_owned).collect();
    for (key, value) in edits {
        let index = pattern
            .captures(key)
            .and_then(|caps| caps.get(1))
            .and_then(|digits| digits.as_str().parse::<usize>().ok())
            .and_then(|line| line.checked_sub(1));
        let Some(index) =
            index.filter(|index| *index < lines.len() && !lines[*index].trim().is_empty())
        else {
            return Err(format!("No string at key \"{key}\""));
        };
        if value.contains('\r') || value.contains('\n') {
            return Err(format!("{key}: a line must not contain a line break"));
        }
        lines[index] = if lines[index].ends_with('\r') {
            format!("{value}\r")
        } else {
            value.clone()
        };
    }
    Ok(lines.join("\n"))
}

/// Rewrites lone surrogate escapes in JSON strings as `\ufffd` so serde_json
/// accepts them; a valid surrogate pair is kept as written.
fn repair_lone_surrogates(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        if !in_string {
            in_string = c == '"';
            out.push(c);
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '\\'
            && chars.get(i + 1) == Some(&'u')
            && let Some(code) = hex4(&chars, i + 2)
        {
            let pair = if (0xd800..=0xdbff).contains(&code)
                && chars.get(i + 6) == Some(&'\\')
                && chars.get(i + 7) == Some(&'u')
            {
                hex4(&chars, i + 8).filter(|low| (0xdc00..=0xdfff).contains(low))
            } else {
                None
            };
            if pair.is_some() {
                out.extend(&chars[i..i + 12]);
                i += 12;
            } else if (0xd800..=0xdfff).contains(&code) {
                out.push_str("\\ufffd");
                i += 6;
            } else {
                out.extend(&chars[i..i + 6]);
                i += 6;
            }
            continue;
        }
        out.push(c);
        if c == '\\'
            && let Some(next) = chars.get(i + 1)
        {
            out.push(*next);
            i += 1;
        }
        i += 1;
    }
    out
}

fn hex4(chars: &[char], at: usize) -> Option<u32> {
    let mut value = 0u32;
    for offset in 0..4 {
        value = value * 16 + chars.get(at + offset)?.to_digit(16)?;
    }
    Some(value)
}

fn number_flag(value: &str, name: &str, min: f64) -> Result<f64, Fail> {
    match value.parse::<f64>() {
        Ok(number) if number.is_finite() && number >= min => Ok(number),
        _ => Err(usage(format!(
            "--{name} must be a number of at least {}",
            js_number(min)
        ))),
    }
}

const APPLY_HELP: &str = r#"100x text apply: Put edited strings back, and check the result. A dry run unless --write.

Usage
  100x text apply <file> <edits.json>

Options
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --format <name>     auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>     csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings       also use strings that look like code, paths or ids
  --json              machine-readable output
  --max <n>           how many findings to list (default 12)
  --write             save the file (without it, a dry run)
  --force             write even when check finds errors
  -h, --help          show this help

Example
  100x text apply en.json edits.json --write

Exits 1 when check finds an error. A usage error exits 2.
Run "100x text --help" for every command."#;

pub(crate) fn run_apply(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(APPLY_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[
        ("profile", true),
        ("level", true),
        ("format", true),
        ("column", true),
        ("all-strings", false),
        ("json", false),
        ("max", true),
        ("write", false),
        ("force", false),
    ];
    let parsed = args::parse(argv, OPTIONS, true)?;
    if parsed.positionals.len() != 2 {
        return Err(usage("apply needs <file> <edits.json>"));
    }
    let file = parsed.positionals[0].clone();
    let edits_path = parsed.positionals[1].clone();
    let (source, encoding) = read_text(&file)?;
    let format = strings_format(&file, parsed.value("format"), &source);
    if format == "prose" {
        return Err(usage(format!("apply works on {STRING_FILES}")));
    }
    let raw = std::fs::read_to_string(&edits_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            usage(format!("no such file: {edits_path}"))
        } else {
            Fail::from(error)
        }
    })?;
    let edits: Value = serde_json::from_str(&repair_lone_surrogates(&raw))
        .map_err(|_| usage(format!("{edits_path} is not valid JSON")))?;
    let Value::Object(object) = &edits else {
        return Err(usage(
            "the edits file must be a JSON object that maps key to new text",
        ));
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (key, value) in object {
        let Value::String(value) = value else {
            return Err(usage(format!("edit \"{key}\" must be a string")));
        };
        pairs.push((key.clone(), value.clone()));
    }
    let after = apply_edits(&source, &format, &pairs, parsed.value("column"))
        .map_err(|message| usage(format!("{file}: {message}")))?;
    let requested = parsed.value("profile").unwrap_or("auto").to_owned();
    let profile = if requested == "auto" {
        "ui".to_owned()
    } else {
        requested
    };
    let result = check_rewrite(
        &source,
        &after,
        &CheckOptions {
            profile: Some(profile),
            level: parsed.value("level").map(str::to_owned),
            format: Some(format.clone()),
            file: Some(file.clone()),
            column: parsed.value("column").map(str::to_owned),
            max_growth: None,
        },
    );
    if parsed.flag("json") {
        let text =
            serde_json::to_string_pretty(&result).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        let max = number_flag(parsed.value("max").unwrap_or("12"), "max", 0.0)?;
        ctx.say(format_check(
            &result,
            &file,
            &format!("{file} + edits"),
            max as usize,
            false,
            false,
        ));
    }
    if !parsed.flag("write") {
        ctx.say("Dry run. Add --write to save.");
        return Ok(if result.ok { 0 } else { 1 });
    }
    if !result.ok && !parsed.flag("force") {
        ctx.say(format!(
            "Not written: {}. Fix the edits, or pass --force.",
            counted(result.errors.len(), "error")
        ));
        return Ok(1);
    }
    std::fs::write(&file, encode_text(&after, encoding))?;
    ctx.say(format!("Wrote {file}"));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_round_trip_keeps_the_byte_order_mark() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.txt");
        std::fs::write(&path, [0xff, 0xfe, b'H', 0, b'i', 0]).unwrap();
        let (text, encoding) = read_text(path.to_str().unwrap()).unwrap();
        assert_eq!(text, "Hi");
        assert_eq!(
            encode_text(&text, encoding),
            vec![0xff, 0xfe, b'H', 0, b'i', 0]
        );
    }

    #[test]
    fn utf16be_write_keeps_the_byte_order_mark() {
        assert_eq!(
            encode_text("Hi", Encoding::Utf16Be),
            vec![0xfe, 0xff, 0, b'H', 0, b'i']
        );
    }

    #[test]
    fn line_zero_is_not_the_first_line() {
        let edits = vec![("line 0".to_owned(), "x".to_owned())];
        let error = apply_edits("one\ntwo\n", "lines", &edits, None).unwrap_err();
        assert_eq!(error, "No string at key \"line 0\"");
    }

    #[test]
    fn a_lone_surrogate_in_the_edits_file_is_repaired() {
        let raw = "{\"k\":\"a\\ud800b\"}";
        let value: Value = serde_json::from_str(&repair_lone_surrogates(raw)).unwrap();
        assert_eq!(value["k"], "a\u{fffd}b");
        let orphan_low = "{\"k\":\"\\udc00\"}";
        let value: Value = serde_json::from_str(&repair_lone_surrogates(orphan_low)).unwrap();
        assert_eq!(value["k"], "\u{fffd}");
    }

    #[test]
    fn a_surrogate_pair_in_the_edits_file_stays() {
        let raw = "{\"k\":\"\\ud83d\\ude00\"}";
        let value: Value = serde_json::from_str(&repair_lone_surrogates(raw)).unwrap();
        assert_eq!(value["k"], "😀");
        let escaped = "{\"k\":\"\\\\ud800\"}";
        let value: Value = serde_json::from_str(&repair_lone_surrogates(escaped)).unwrap();
        assert_eq!(value["k"], "\\ud800");
    }
}
