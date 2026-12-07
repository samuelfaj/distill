// Modified for Distill by Samuel Fajreldines, 2026.
//! The options and the edits a run plants (upstream `readOptions`, `readEdits`,
//! `coveredFiles`, `chooseTargets` in `lib/mutate.mjs`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::tokenizer::Site;
use crate::Fail;
use crate::args::Parsed;
use crate::tsv::Row;
use crate::verify::{self, TEST_FILE};

pub const DEFAULTS_MAX: usize = 300;
pub const DEFAULTS_SEED: f64 = 1.0;
pub const DEFAULTS_JOBS: usize = 1;
pub const TIMEOUT_LEAST: u32 = 1;
pub const TIMEOUT_MOST: u32 = 600;
pub const BIGGEST_FILE: u64 = 400 * 1024;

static JS_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(?:mjs|cjs|js|jsx|ts|tsx)$").unwrap());
static SYNTAX_CHECKED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(?:mjs|cjs|js)$").unwrap());
static LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+)-(\d+)$").unwrap());

pub fn is_js_file(file: &str) -> bool {
    JS_FILE.is_match(file)
}

pub fn is_syntax_checked(file: &str) -> bool {
    SYNTAX_CHECKED.is_match(file)
}

/// The numbers a command line gives.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub lines: Option<(f64, f64)>,
    pub min: Option<f64>,
    pub max: f64,
    pub seed: f64,
    pub jobs: usize,
    pub timeout_sec: Option<u32>,
}

fn number(text: &str) -> f64 {
    let text = text.trim_matches(super::tokenizer::js_space);
    if text.is_empty() {
        return 0.0;
    }
    let (sign, body, signed) = match text.strip_prefix('-') {
        Some(body) => (-1.0, body, true),
        None => match text.strip_prefix('+') {
            Some(body) => (1.0, body, true),
            None => (1.0, text, false),
        },
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    // `Number` reads one leading sign at most: "--5" and "+-0" are NaN.
    if body.starts_with(['+', '-']) {
        return f64::NAN;
    }
    if !signed && body.len() > 2 && body.is_char_boundary(2) {
        let digits = &body[2..];
        let radix = match &body[..2] {
            "0x" | "0X" => 16,
            "0b" | "0B" => 2,
            "0o" | "0O" => 8,
            _ => 0,
        };
        if radix != 0 {
            if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
                return f64::NAN;
            }
            return match i128::from_str_radix(digits, radix) {
                Ok(value) => sign * value as f64,
                Err(_) => f64::NAN,
            };
        }
    }
    let decimal = body
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'));
    if !decimal {
        return f64::NAN;
    }
    body.parse::<f64>().unwrap_or(f64::NAN) * sign
}

fn whole(
    name: &str,
    text: Option<&str>,
    fallback: f64,
    least: i64,
    most: Option<i64>,
) -> Result<f64, Fail> {
    let Some(text) = text else {
        return Ok(fallback);
    };
    let value = number(text);
    let in_range = value.is_finite()
        && value.fract() == 0.0
        && value >= least as f64
        && most.is_none_or(|most| value <= most as f64);
    if !in_range {
        let range = match most {
            Some(most) => format!("from {least} to {most}"),
            None => format!("from {least}"),
        };
        return Err(Fail::new(format!(
            "--{name} must be a whole number {range}. Got \"{text}\"."
        )));
    }
    Ok(value)
}

/// A seed as JavaScript's `seed >>> 0` reads it: the number truncated to an
/// integer, then taken modulo 2^32.
pub fn seed_bits(seed: f64) -> u32 {
    seed.rem_euclid(4_294_967_296.0) as u32
}

/// `--lines`, `--min` and the plan flags, refused in a sentence.
pub fn read_options(values: &Parsed) -> Result<Options, Fail> {
    let mut lines = None;
    if let Some(text) = values.value("lines") {
        let found = LINES.captures(text);
        let parsed = found.as_ref().and_then(|found| {
            let from = found.get(1)?.as_str().parse::<f64>().ok()?;
            let to = found.get(2)?.as_str().parse::<f64>().ok()?;
            (from >= 1.0 && from <= to).then_some((from, to))
        });
        match parsed {
            Some(range) => lines = Some(range),
            None => {
                return Err(Fail::new(format!(
                    "--lines takes two line numbers, like --lines 40-66, the first not after the second. Got \"{text}\"."
                )));
            }
        }
    }
    let min = match values.value("min") {
        None => None,
        Some(text) => {
            let value = number(text);
            if !(0.0..=100.0).contains(&value) {
                return Err(Fail::new(format!(
                    "--min is a percent from 0 to 100. Got \"{text}\"."
                )));
            }
            Some(value)
        }
    };
    let max = whole("max", values.value("max"), DEFAULTS_MAX as f64, 1, None)?;
    let seed = whole("seed", values.value("seed"), DEFAULTS_SEED, 0, None)?;
    let jobs = whole("jobs", values.value("jobs"), DEFAULTS_JOBS as f64, 1, None)? as usize;
    let timeout_sec = match values.value("timeout") {
        None => None,
        Some(text) => Some(whole(
            "timeout",
            Some(text),
            0.0,
            TIMEOUT_LEAST as i64,
            Some(TIMEOUT_MOST as i64),
        )? as u32),
    };
    Ok(Options {
        lines,
        min,
        max,
        seed,
        jobs,
        timeout_sec,
    })
}

const SHAPE: &str = "[{\"file\": \"src/pay.py\", \"find\": \"amount < 1\", \"replace\": \"amount < 0\", \"why\": \"the limit moved\"}]";

/// The edits a person wrote for a language the tool does not read.
#[derive(Debug, Default)]
pub struct Edits {
    pub errors: Vec<String>,
    pub sites: Vec<Site>,
}

/// `String(value)` for the values a JSON file can hold: an array joins its
/// elements with commas, and an object is `[object Object]`.
fn as_text(value: Option<&serde_json::Value>) -> String {
    fn js_string(value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Number(number) => number
                .as_f64()
                .map_or_else(|| number.to_string(), super::tokenizer::js_number),
            serde_json::Value::Bool(flag) => flag.to_string(),
            serde_json::Value::Null => String::new(),
            serde_json::Value::Array(items) => {
                items.iter().map(js_string).collect::<Vec<_>>().join(",")
            }
            serde_json::Value::Object(_) => "[object Object]".to_owned(),
        }
    }
    value.map_or_else(String::new, js_string)
}

#[allow(
    clippy::too_many_lines,
    reason = "one loop over the edits keeps each error in the order the file lists them"
)]
pub fn read_edits(root: &Path, cwd: &Path, row: &Row, edits_file: &str) -> Edits {
    let path = cwd.join(edits_file);
    let why = match fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "there is no such file",
        Ok(meta) if meta.is_dir() => "it is a folder",
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            "this account may not read it"
        }
        _ => {
            let text = match fs::read(&path)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Edits {
                        errors: vec![format!(
                            "cannot read {edits_file}: this account may not read it. The file holds a list of edits, such as {SHAPE}"
                        )],
                        sites: Vec::new(),
                    };
                }
                Err(_) => {
                    return Edits {
                        errors: vec![format!(
                            "cannot read {edits_file}: it cannot be read. The file holds a list of edits, such as {SHAPE}"
                        )],
                        sites: Vec::new(),
                    };
                }
            };
            let list: serde_json::Value = match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(_) => {
                    return Edits {
                        errors: vec![format!(
                            "cannot read {edits_file}: it is not JSON. The file holds a list of edits, such as {SHAPE}"
                        )],
                        sites: Vec::new(),
                    };
                }
            };
            let Some(list) = list.as_array() else {
                return Edits {
                    errors: vec![format!(
                        "{edits_file} must hold a list of edits, such as {SHAPE}"
                    )],
                    sites: Vec::new(),
                };
            };
            if list.is_empty() {
                return Edits {
                    errors: vec![format!(
                        "{edits_file} must hold a list of edits, such as {SHAPE}"
                    )],
                    sites: Vec::new(),
                };
            }
            let id = row.get("id").map_or("", String::as_str);
            let covered = covered_files(root, row);
            let mut errors = Vec::new();
            let mut sites = Vec::new();
            for (number, edit) in list.iter().enumerate() {
                let at = format!("edit {} of {edits_file}", number + 1);
                let file = {
                    let text = as_text(edit.get("file"));
                    without_dot_slash(&text).to_owned()
                };
                if !covered.contains(&file) {
                    errors.push(format!(
                        "{at}: {} is not covered by {id}, so a defect there is not this check's to catch",
                        if file.is_empty() { "(no file)" } else { &file }
                    ));
                    continue;
                }
                let find = edit.get("find").and_then(serde_json::Value::as_str);
                let replace = edit.get("replace").and_then(serde_json::Value::as_str);
                let (Some(find), Some(replace)) = (find, replace) else {
                    errors.push(format!(
                        "{at}: find and replace must be text, and find cannot be empty"
                    ));
                    continue;
                };
                if find.is_empty() {
                    errors.push(format!(
                        "{at}: find and replace must be text, and find cannot be empty"
                    ));
                    continue;
                }
                let source = fs::read(verify::inside(root, &file))
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                let Some(first) = source.find(find) else {
                    errors.push(format!("{at}: the text to find is not in {file}"));
                    continue;
                };
                let after_first = find.chars().next().map_or(0, char::len_utf8);
                if source[first + after_first..].contains(find) {
                    errors.push(format!(
                        "{at}: the text to find is in {file} more than once. Make it longer so that it names one place"
                    ));
                    continue;
                }
                let line = source[..first].matches('\n').count() + 1;
                sites.push(Site {
                    file,
                    op: "edit",
                    start: first,
                    end: first + find.len(),
                    from: find.to_owned(),
                    to: replace.to_owned(),
                    line,
                    col: 1,
                    why: edit
                        .get("why")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
            return Edits { errors, sites };
        }
    };
    Edits {
        errors: vec![format!(
            "cannot read {edits_file}: {why}. The file holds a list of edits, such as {SHAPE}"
        )],
        sites: Vec::new(),
    }
}

/// The files a row covers, deduplicated and sorted by name.
pub fn covered_files(root: &Path, row: &Row) -> Vec<String> {
    let mut files = Vec::new();
    for entry in verify::split_covers(row.get("covers").map_or("", String::as_str)) {
        verify::walk(root, &entry, &mut files);
    }
    let unique: BTreeSet<String> = files.into_iter().collect();
    let mut unique: Vec<String> = unique.into_iter().collect();
    unique.sort_by(|left, right| verify::utf16_cmp(left, right));
    unique
}

/// The name without one leading `./`, as upstream's `replace(/^\.\//, '')`.
fn without_dot_slash(file: &str) -> &str {
    file.strip_prefix("./").unwrap_or(file)
}

/// The result of choosing which files to edit.
#[derive(Debug, Default)]
pub struct Targets {
    pub errors: Vec<String>,
    pub reason: Option<&'static str>,
    pub files: Vec<String>,
}

/// The covered code to plant defects in, or a sentence saying why none.
pub fn choose_targets(root: &Path, row: &Row, asked: &[String]) -> Targets {
    let id = row.get("id").map_or("", String::as_str);
    let covered = covered_files(root, row);
    if !asked.is_empty() {
        let names: Vec<String> = asked
            .iter()
            .map(|file| without_dot_slash(file).to_owned())
            .collect();
        let outside: Vec<&String> = names
            .iter()
            .filter(|file| !covered.contains(file))
            .collect();
        if !outside.is_empty() {
            let names: Vec<&str> = outside.into_iter().map(String::as_str).collect();
            return Targets {
                errors: vec![format!(
                    "{} {} not covered by {id}, so a defect there is not this check's to catch. 100x verify status shows what it covers",
                    names.join(", "),
                    if names.len() == 1 { "is" } else { "are" }
                )],
                reason: None,
                files: Vec::new(),
            };
        }
        return Targets {
            errors: Vec::new(),
            reason: None,
            files: names,
        };
    }
    let files: Vec<String> = covered
        .into_iter()
        .filter(|file| {
            is_js_file(file) && !TEST_FILE.is_match(file) && !file.starts_with("verify/")
        })
        .collect();
    if files.is_empty() {
        return Targets {
            errors: vec![format!(
                "{id} covers no JavaScript or TypeScript code outside tests and verify/, which are the files this command edits on its own. Name a covered file with --file, or write the edits yourself and pass them with --edits <file>"
            )],
            reason: Some("no-code"),
            files: Vec::new(),
        };
    }
    Targets {
        errors: Vec::new(),
        reason: None,
        files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args;

    fn parsed(words: &[&str]) -> Parsed {
        let args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        args::parse(
            &args,
            &[
                ("lines", true),
                ("max", true),
                ("seed", true),
                ("jobs", true),
                ("timeout", true),
                ("min", true),
            ],
            true,
        )
        .expect("parses")
    }

    #[test]
    fn an_array_file_name_is_joined_with_commas_as_javascript_names_it() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::write(
            root.join("edits.json"),
            r#"[{"file":["src","a.js"],"find":"===","replace":"!=="}]"#,
        )
        .expect("write");
        let mut row = Row::new();
        row.insert("id".to_owned(), "a".to_owned());
        row.insert("covers".to_owned(), "src/a.js".to_owned());
        let edits = read_edits(root, root, &row, "edits.json");
        assert_eq!(edits.errors.len(), 1, "{:?}", edits.errors);
        assert!(
            edits.errors[0].contains("src,a.js is not covered"),
            "{:?}",
            edits.errors
        );
    }

    #[test]
    fn a_hand_written_edit_reads_a_source_with_invalid_bytes_as_upstream_does() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/a.js"), b"if (a === b) {}\xFF\n").expect("write");
        fs::write(
            root.join("edits.json"),
            r#"[{"file":"src/a.js","find":"===","replace":"!=="}]"#,
        )
        .expect("write");
        let mut row = Row::new();
        row.insert("id".to_owned(), "a".to_owned());
        row.insert("covers".to_owned(), "src/a.js".to_owned());
        let edits = read_edits(root, root, &row, "edits.json");
        assert_eq!(edits.errors, Vec::<String>::new());
        assert_eq!(edits.sites.len(), 1, "{:?}", edits.sites);
        assert_eq!(edits.sites[0].line, 1);
    }

    #[test]
    fn an_edits_file_with_invalid_utf8_is_read_lossily() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/a.js"), "if (a === b) {}\n").expect("write");
        fs::write(
            root.join("edits.json"),
            b"[{\"file\":\"src/a.js\",\"find\":\"===\",\"replace\":\"!==\xFF\"}]",
        )
        .expect("write");
        let mut row = Row::new();
        row.insert("id".to_owned(), "a".to_owned());
        row.insert("covers".to_owned(), "src/a.js".to_owned());
        let edits = read_edits(root, root, &row, "edits.json");
        assert_eq!(edits.errors, Vec::<String>::new());
        assert_eq!(edits.sites.len(), 1, "{:?}", edits.sites);
        assert_eq!(edits.sites[0].to, "!==\u{FFFD}");
    }

    #[test]
    fn covered_files_sorts_by_utf16_code_unit_as_upstream_does() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/a\u{e000}.js"), "").expect("write");
        fs::write(root.join("src/a\u{1f600}.js"), "").expect("write");
        let mut row = Row::new();
        row.insert("covers".to_owned(), "src".to_owned());
        assert_eq!(
            covered_files(root, &row),
            vec![
                "src/a\u{1f600}.js".to_owned(),
                "src/a\u{e000}.js".to_owned()
            ]
        );
    }

    #[test]
    fn a_signed_or_underscored_number_is_read_as_javascript_reads_it() {
        let refused = |words: &[&str]| read_options(&parsed(words)).unwrap_err().message;
        assert_eq!(
            refused(&["--max", "+0x10"]),
            "--max must be a whole number from 1. Got \"+0x10\"."
        );
        assert_eq!(
            refused(&["--max", "0x1_0"]),
            "--max must be a whole number from 1. Got \"0x1_0\"."
        );
        assert_eq!(
            refused(&["--max=--5"]),
            "--max must be a whole number from 1. Got \"--5\"."
        );
        assert_eq!(
            refused(&["--max=++5"]),
            "--max must be a whole number from 1. Got \"++5\"."
        );
        assert_eq!(
            refused(&["--seed=+-0"]),
            "--seed must be a whole number from 0. Got \"+-0\"."
        );
        assert_eq!(
            refused(&["--seed", "+ 5"]),
            "--seed must be a whole number from 0. Got \"+ 5\"."
        );
        assert_eq!(
            read_options(&parsed(&["--max", "0x10"])).expect("hex").max,
            16.0
        );
    }

    #[test]
    fn a_number_is_trimmed_of_javascript_space_only() {
        let plan = read_options(&parsed(&["--max", "\u{feff}5"])).expect("bom");
        assert_eq!(plan.max, 5.0);
        assert_eq!(
            read_options(&parsed(&["--max", "\u{85}5"]))
                .unwrap_err()
                .message,
            "--max must be a whole number from 1. Got \"\u{85}5\"."
        );
    }

    #[test]
    fn only_one_leading_dot_slash_is_removed() {
        assert_eq!(without_dot_slash("./src/a.js"), "src/a.js");
        assert_eq!(without_dot_slash(".//src/a.js"), "/src/a.js");
        assert_eq!(without_dot_slash("././src/a.js"), "./src/a.js");
        assert_eq!(without_dot_slash("src/a.js"), "src/a.js");

        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/a.js"), "if (a === b) {}\n").expect("write");
        let mut row = Row::new();
        row.insert("id".to_owned(), "a".to_owned());
        row.insert("covers".to_owned(), "src/a.js".to_owned());
        let found = choose_targets(root, &row, &["./src/a.js".to_owned()]);
        assert_eq!(found.files, vec!["src/a.js".to_owned()], "{found:?}");
        let second = choose_targets(root, &row, &["././src/a.js".to_owned()]);
        assert!(second.files.is_empty(), "{second:?}");
        assert!(
            second.errors[0].contains("./src/a.js is not covered by a"),
            "{second:?}"
        );
    }

    #[test]
    fn a_duplicate_edit_that_overlaps_the_first_match_is_refused_as_more_than_once() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/a.js"), "if (a === b) {}\n").expect("write");
        fs::write(
            root.join("edits.json"),
            r#"[{"file":"src/a.js","find":"==","replace":"!="}]"#,
        )
        .expect("write");
        let mut row = Row::new();
        row.insert("id".to_owned(), "a".to_owned());
        row.insert("covers".to_owned(), "src/a.js".to_owned());
        let edits = read_edits(root, root, &row, "edits.json");
        assert!(edits.sites.is_empty(), "{:?}", edits.errors);
        assert!(
            edits
                .errors
                .iter()
                .any(|error| error.contains("more than once")),
            "{:?}",
            edits.errors
        );
    }

    #[test]
    fn a_seed_larger_than_thirty_two_bits_is_kept_as_given_and_truncated_only_for_sampling() {
        let plan = read_options(&parsed(&["--seed", "5000000000"])).expect("seed");
        assert_eq!(plan.seed, 5_000_000_000.0);
        assert_eq!(seed_bits(plan.seed), 705_032_704);
    }

    #[test]
    fn option_errors_are_reported_in_the_order_max_seed_jobs_timeout() {
        let refused = |words: &[&str]| read_options(&parsed(words)).unwrap_err().message;
        assert!(refused(&["--timeout", "0", "--max", "0"]).starts_with("--max "));
        assert!(refused(&["--timeout", "0", "--seed=-1"]).starts_with("--seed "));
        assert!(refused(&["--timeout", "0", "--jobs", "0"]).starts_with("--jobs "));
        assert!(refused(&["--max", "0", "--seed=-1"]).starts_with("--max "));
    }

    #[test]
    fn read_options_takes_the_least_and_refuses_below_it_with_the_option_name() {
        let plan = read_options(&parsed(&[])).expect("empty");
        assert_eq!(
            plan,
            Options {
                lines: None,
                min: None,
                max: 300.0,
                seed: 1.0,
                jobs: 1,
                timeout_sec: None
            }
        );
        assert_eq!(
            read_options(&parsed(&[
                "--max",
                "1",
                "--seed",
                "0",
                "--jobs",
                "1",
                "--timeout",
                "1"
            ]))
            .expect("least")
            .timeout_sec,
            Some(1)
        );
        let refused = |words: &[&str]| read_options(&parsed(words)).unwrap_err().message;
        assert_eq!(
            refused(&["--max", "0"]),
            "--max must be a whole number from 1. Got \"0\"."
        );
        assert_eq!(
            refused(&["--seed=-1"]),
            "--seed must be a whole number from 0. Got \"-1\"."
        );
        assert_eq!(
            refused(&["--jobs", "0"]),
            "--jobs must be a whole number from 1. Got \"0\"."
        );
        assert_eq!(
            refused(&["--timeout", "0"]),
            "--timeout must be a whole number from 1 to 600. Got \"0\"."
        );
        assert_eq!(
            refused(&["--timeout", "2.5"]),
            "--timeout must be a whole number from 1 to 600. Got \"2.5\"."
        );
        assert_eq!(
            refused(&["--timeout", "601"]),
            "--timeout must be a whole number from 1 to 600. Got \"601\"."
        );
        assert_eq!(
            refused(&["--jobs", "many"]),
            "--jobs must be a whole number from 1. Got \"many\"."
        );
        assert_eq!(
            read_options(&parsed(&["--min", "0"])).expect("min").min,
            Some(0.0)
        );
        assert_eq!(
            read_options(&parsed(&["--min", "100"])).expect("min").min,
            Some(100.0)
        );
        assert_eq!(
            refused(&["--min=-1"]),
            "--min is a percent from 0 to 100. Got \"-1\"."
        );
        assert_eq!(
            refused(&["--min", "101"]),
            "--min is a percent from 0 to 100. Got \"101\"."
        );
        assert_eq!(
            refused(&["--min", "5％"]),
            "--min is a percent from 0 to 100. Got \"5％\"."
        );
        assert_eq!(
            refused(&["--min", "5%"]),
            "--min is a percent from 0 to 100. Got \"5%\"."
        );
        assert_eq!(
            read_options(&parsed(&["--lines", "3-3"]))
                .expect("lines")
                .lines,
            Some((3.0, 3.0))
        );
        assert_eq!(
            read_options(&parsed(&["--max", "1e30"])).expect("max").max,
            1e30
        );
        assert_eq!(
            read_options(&parsed(&["--lines", "1-99999999999999999999"]))
                .expect("big lines")
                .lines,
            Some((1.0, 1e20))
        );
        for bad in ["4-3", "0-3", "3", "a-b", "3-"] {
            assert_eq!(
                refused(&["--lines", bad]),
                format!(
                    "--lines takes two line numbers, like --lines 40-66, the first not after the second. Got \"{bad}\"."
                )
            );
        }
    }
}
