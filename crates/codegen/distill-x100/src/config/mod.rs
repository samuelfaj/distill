// Modified for Distill by Samuel Fajreldines, 2026.
//! Settings: defaults, the global file and the project file (upstream `lib/config.mjs`).

mod command;
pub(crate) mod helper;

pub(crate) use helper::helper_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::{Map, Number, Value, json};

use crate::Fail;
use crate::paths;

pub use command::{USAGE, run};

/// The role names a model can be set for.
pub const ROLES: [&str; 5] = ["builder", "review", "fallback", "quick", "overnight"];

/// The settings a preset moves together.
pub const PRESET_KEYS: [&str; 3] = ["polish.passes", "review.rounds", "depth.max"];

/// The presets: `lite` and `medium` hold values, `standard` is null and puts the keys back.
pub static PRESETS: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "lite": { "polish.passes": 1, "review.rounds": 2, "depth.max": 2 },
        "medium": { "polish.passes": 2, "review.rounds": 3, "depth.max": 3 },
        "standard": null,
    })
});

static DEFAULTS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("defaults.json")).expect("defaults.json"));

const FREE_FORM: [&str; 5] = [
    "review.options",
    "review.fallbackOptions",
    "builder.options",
    "quick.options",
    "overnight.options",
];
const GLOBAL_ONLY: [&str; 2] = ["helper.only", "helper.ceiling"];
const SHELL_COMMANDS: [&str; 2] = ["review.command", "deploy.previewCommand"];

#[derive(Debug, Clone)]
pub struct Files {
    pub global: PathBuf,
    pub local: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub level: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct Loaded {
    pub defaults: Value,
    pub global: Value,
    pub local: Value,
    pub effective: Value,
    pub files: Files,
    pub problems: Vec<Problem>,
}

struct Rule {
    key: &'static str,
    types: Option<&'static [&'static str]>,
    values: Option<&'static [&'static str]>,
    min: Option<f64>,
    max: Option<f64>,
    whole: bool,
    lock: bool,
}

const SCHEMA: [Rule; 39] = [
    Rule {
        key: "review.enabled",
        types: Some(&["boolean"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.provider",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.driverKind",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.model",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.command",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.options",
        types: Some(&["object"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.fallbackModel",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.fallbackOptions",
        types: Some(&["object"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.timeoutMinutes",
        types: Some(&["number"]),
        values: None,
        min: Some(1.0),
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.rounds",
        types: Some(&["number"]),
        values: None,
        min: Some(1.0),
        max: Some(10.0),
        whole: false,
        lock: false,
    },
    Rule {
        key: "review.grind",
        types: Some(&["boolean"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "builder.provider",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "builder.model",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "builder.options",
        types: Some(&["object"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "quick.provider",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "quick.model",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "quick.options",
        types: Some(&["object"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "overnight.provider",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "overnight.model",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "overnight.options",
        types: Some(&["object"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "core.enabled",
        types: Some(&["boolean"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "verify.enabled",
        types: Some(&["boolean"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "polish.passes",
        types: Some(&["number"]),
        values: None,
        min: Some(0.0),
        max: Some(10.0),
        whole: false,
        lock: false,
    },
    Rule {
        key: "polish.dudPasses",
        types: Some(&["number"]),
        values: None,
        min: Some(0.0),
        max: Some(10.0),
        whole: false,
        lock: false,
    },
    Rule {
        key: "depth.predictedFollowups",
        types: Some(&["boolean"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "depth.max",
        types: Some(&["number"]),
        values: None,
        min: Some(0.0),
        max: Some(12.0),
        whole: false,
        lock: false,
    },
    Rule {
        key: "variants.count",
        types: Some(&["number"]),
        values: None,
        min: Some(1.0),
        max: Some(12.0),
        whole: false,
        lock: false,
    },
    Rule {
        key: "variants.parallel",
        types: Some(&["boolean"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "subagents.atOnce",
        types: Some(&["number"]),
        values: None,
        min: Some(1.0),
        max: Some(32.0),
        whole: true,
        lock: false,
    },
    Rule {
        key: "helper.only",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: true,
    },
    Rule {
        key: "helper.ceiling",
        types: Some(&["number", "null"]),
        values: None,
        min: Some(1.0),
        max: Some(32.0),
        whole: true,
        lock: false,
    },
    Rule {
        key: "test.budget",
        types: None,
        values: Some(&["quick-only", "after-polish", "full"]),
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "deploy.preview",
        types: None,
        values: Some(&["auto", "ask", "off"]),
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "deploy.prod",
        types: None,
        values: Some(&["on-say-so", "never"]),
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "deploy.previewCommand",
        types: Some(&["string", "null"]),
        values: None,
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "watchdog.mode",
        types: None,
        values: Some(&["schedule", "off"]),
        min: None,
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "watchdog.intervalMinutes",
        types: Some(&["number"]),
        values: None,
        min: Some(1.0),
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "morning.windowHours",
        types: Some(&["number"]),
        values: None,
        min: Some(1.0),
        max: None,
        whole: false,
        lock: false,
    },
    Rule {
        key: "budget.tokens",
        types: Some(&["number", "null"]),
        values: None,
        min: Some(1.0),
        max: None,
        whole: false,
        lock: false,
    },
];

pub const GRIND_STALL: i64 = 3;
pub const GRIND_LIMIT: i64 = 15;

/// The built-in settings.
pub fn defaults() -> Value {
    DEFAULTS.clone()
}

fn is_plain(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

fn number_text(value: &Value) -> String {
    value
        .as_f64()
        .map(|number| {
            if number.is_finite() && number.fract() == 0.0 && number.abs() < 1e21 {
                format!("{number:.0}")
            } else {
                format!("{number}")
            }
        })
        .unwrap_or_else(|| "0".to_owned())
}

fn normalize_numbers(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() <= 9_007_199_254_740_992.0 => {
                Value::Number(Number::from(float as i64))
            }
            _ => Value::Number(number),
        },
        Value::Array(values) => Value::Array(values.into_iter().map(normalize_numbers).collect()),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, normalize_numbers(value)))
                .collect(),
        ),
        other => other,
    }
}

// serde_json and V8 word a syntax error differently; this says it the way Node's JSON.parse does.
pub(crate) fn json_error_reason(error: &serde_json::Error, text: &str) -> String {
    let message = error.to_string();
    let reason = message.split(" at line ").next().unwrap_or(&message);
    let mut line = error.line().max(1);
    let raw_column = error.column();
    let eof = reason.starts_with("EOF");
    let position = if raw_column == 0 && line > 1 {
        // serde_json points just past a bad control character, at the start of the next line.
        line -= 1;
        char_index(text, line + 1, 1).saturating_sub(1)
    } else {
        let column = char_column(text, line, raw_column);
        char_index(text, line, column) + usize::from(eof)
    };
    let line_start = char_index(text, line, 1);
    let at = format!(
        "at position {position} (line {line} column {})",
        position.saturating_sub(line_start) + 1
    );
    let previous = text
        .chars()
        .take(position)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find(|c| !c.is_whitespace());
    let token = || match text.chars().nth(position) {
        Some(c) => {
            let chars = text.chars().collect::<Vec<_>>();
            let (start, end) = if chars.len() <= 20 {
                (0, chars.len())
            } else {
                (
                    position.saturating_sub(10),
                    (position + 10).min(chars.len()),
                )
            };
            let snippet = chars[start..end].iter().collect::<String>();
            format!(
                "Unexpected token '{c}', {}\"{snippet}\"{} is not valid JSON",
                if start > 0 { "..." } else { "" },
                if end < chars.len() { "..." } else { "" }
            )
        }
        None => "Unexpected end of JSON input".to_owned(),
    };
    match reason {
        "key must be a string" => {
            if previous == Some('{') {
                format!("Expected property name or '}}' in JSON {at}")
            } else {
                format!("Expected double-quoted property name in JSON {at}")
            }
        }
        "expected `:`" => format!("Expected ':' after property name in JSON {at}"),
        "expected `,` or `}`" => {
            format!("Expected ',' or '}}' after property value in JSON {at}")
        }
        "expected `,` or `]`" => format!("Expected ',' or ']' after array element in JSON {at}"),
        "trailing comma" => {
            if text.chars().nth(position) == Some('}') {
                format!("Expected double-quoted property name in JSON {at}")
            } else {
                token()
            }
        }
        "trailing characters" => {
            format!("Unexpected non-whitespace character after JSON {at}")
        }
        "expected value" => token(),
        "EOF while parsing a string" => format!("Unterminated string in JSON {at}"),
        "EOF while parsing a value" => "Unexpected end of JSON input".to_owned(),
        "EOF while parsing an object" => {
            let trimmed = text.trim_end();
            let last = trimmed.chars().last();
            let wording = if last == Some(',') {
                "Expected double-quoted property name in JSON"
            } else if last == Some('{') {
                "Expected property name or '}' in JSON"
            } else if last == Some('"') && last_string_is_key(trimmed) {
                "Expected ':' after property name in JSON"
            } else {
                "Expected ',' or '}' after property value in JSON"
            };
            format!("{wording} {at}")
        }
        "EOF while parsing a list" => {
            let trimmed = text.trim_end();
            if trimmed.ends_with(',') || trimmed == "[" {
                "Unexpected end of JSON input".to_owned()
            } else {
                format!("Expected ',' or ']' after array element in JSON {at}")
            }
        }
        "invalid escape" => format!("Bad escaped character in JSON {at}"),
        reason if reason.starts_with("control character") => {
            format!("Bad control character in string literal in JSON {at}")
        }
        _ => message,
    }
}

// serde_json counts columns in bytes; Node counts characters.
fn char_column(text: &str, line: usize, byte_column: usize) -> usize {
    let mut start = 0;
    for _ in 1..line {
        match text[start..].find('\n') {
            Some(offset) => start += offset + 1,
            None => return 1,
        }
    }
    let mut remaining = byte_column.saturating_sub(1);
    let mut chars = 0;
    for c in text[start..].chars() {
        if remaining < c.len_utf8() {
            break;
        }
        remaining -= c.len_utf8();
        chars += 1;
    }
    chars + 1
}

fn char_index(text: &str, line: usize, column: usize) -> usize {
    let mut index = 0;
    let mut number = 1;
    for c in text.chars() {
        if number == line {
            return index + column.saturating_sub(1);
        }
        if c == '\n' {
            number += 1;
        }
        index += 1;
    }
    index + column.saturating_sub(1)
}

fn last_string_is_key(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut opening = chars.len().saturating_sub(1);
    while opening > 0 {
        opening -= 1;
        if chars[opening] == '"' {
            let mut backslashes = 0;
            let mut at = opening;
            while at > 0 && chars[at - 1] == '\\' {
                backslashes += 1;
                at -= 1;
            }
            if backslashes % 2 == 0 {
                break;
            }
        }
    }
    matches!(
        chars[..opening].iter().rev().find(|c| !c.is_whitespace()),
        Some('{') | Some(',')
    )
}

fn read_json(file: Option<&Path>) -> Result<Value, Fail> {
    let Some(file) = file else {
        return Ok(json!({}));
    };
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(error) => {
            return Err(crate::jsonfile::bad_json(
                file,
                &error.to_string(),
                "the defaults apply again",
            ));
        }
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let parsed = match serde_json::from_str::<Value>(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(crate::jsonfile::bad_json(
                file,
                &json_error_reason(&error, &text),
                "the defaults apply again",
            ));
        }
    };
    if parsed.is_object() {
        return Ok(normalize_numbers(parsed));
    }
    let kind = match parsed {
        Value::Null => "null".to_owned(),
        Value::Array(_) => "an array".to_owned(),
        Value::String(_) => "a string".to_owned(),
        Value::Number(_) => "a number".to_owned(),
        Value::Bool(_) => "a boolean".to_owned(),
        Value::Object(_) => "an object".to_owned(),
    };
    Err(crate::jsonfile::bad_json(
        file,
        &format!("The file holds {kind}, and a config file is a JSON object"),
        "the defaults apply again",
    ))
}

/// The config files and the project they belong to.
pub fn files(cwd: &Path, global: &Path) -> Files {
    let root = paths::find_project_root(cwd, global);
    Files {
        global: global.join("config.json"),
        local: root
            .as_ref()
            .map(|root| paths::project_file(root, &["config.json"])),
        project_root: root,
    }
}

/// Deep merge where a value in `over` wins; objects merge, everything else replaces.
pub fn merge(base: &Value, over: &Value) -> Value {
    let Some(over) = over.as_object() else {
        return over.clone();
    };
    let mut out = base.as_object().cloned().unwrap_or_default();
    for (key, value) in over {
        let merged = merge(out.get(key).unwrap_or(&Value::Null), value);
        out.insert(key.clone(), merged);
    }
    Value::Object(out)
}

pub fn get_path<'a>(value: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut node = value;
    for key in dotted.split('.') {
        node = match node {
            Value::Object(map) => map.get(key)?,
            Value::Array(items) => items.get(array_index(key)?)?,
            _ => return None,
        };
    }
    Some(node)
}

// A key JavaScript reads as an array index: digits with no leading zero.
fn array_index(key: &str) -> Option<usize> {
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse().ok()
}

pub fn set_path(value: &mut Value, dotted: &str, new: Value) {
    let keys: Vec<&str> = dotted.split('.').collect();
    let (last, parents) = keys.split_last().expect("a dotted path has a key");
    let mut node = value;
    for key in parents {
        if !node.is_object() {
            *node = json!({});
        }
        let map = node.as_object_mut().expect("an object");
        let entry = map.entry((*key).to_owned()).or_insert(Value::Null);
        if !entry.is_object() {
            *entry = json!({});
        }
        node = entry;
    }
    if !node.is_object() {
        *node = json!({});
    }
    node.as_object_mut()
        .expect("an object")
        .insert((*last).to_owned(), new);
}

pub fn unset_path(value: &mut Value, dotted: &str) {
    let keys: Vec<&str> = dotted.split('.').collect();
    let (last, parents) = keys.split_last().expect("a dotted path has a key");
    let mut node = value;
    for key in parents {
        let Some(next) = node.as_object_mut().and_then(|map| map.get_mut(*key)) else {
            return;
        };
        if !next.is_object() {
            return;
        }
        node = next;
    }
    if let Some(map) = node.as_object_mut() {
        map.shift_remove(*last);
    }
}

fn coerce(text: &str) -> Value {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => normalize_numbers(value),
        Err(_) => Value::String(text.to_owned()),
    }
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Array(_) => "array",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::Object(_) => "object",
        Value::String(_) => "string",
    }
}

/// Whether a dotted path names a known setting or a free-form option under one.
pub fn is_known_path(dotted: &str) -> bool {
    SCHEMA.iter().any(|rule| rule.key == dotted)
        || FREE_FORM
            .iter()
            .any(|free| dotted == *free || dotted.starts_with(&format!("{free}.")))
}

/// Problems in a merged config, errors first in schema order then unknown keys.
pub fn validate(config: &Value) -> Vec<Problem> {
    let mut problems = Vec::new();
    for rule in &SCHEMA {
        let Some(value) = get_path(config, rule.key) else {
            continue;
        };
        let kind = kind_of(value);
        let mut handled = false;
        if let Some(values) = rule.values
            && !value.as_str().is_some_and(|value| values.contains(&value))
        {
            problems.push(Problem {
                level: "error".to_owned(),
                path: rule.key.to_owned(),
                message: format!(
                    "must be one of {}. Got {}.",
                    values.join(", "),
                    serde_json::to_string(value).unwrap_or_default()
                ),
            });
            handled = true;
        }
        if !handled
            && let Some(types) = rule.types
            && !types.contains(&kind)
        {
            problems.push(Problem {
                level: "error".to_owned(),
                path: rule.key.to_owned(),
                message: format!("must be {}. Got {kind}.", types.join(" or ")),
            });
            handled = true;
        }
        if handled {
            continue;
        }
        if kind == "number" {
            let number = value.as_f64().unwrap_or(0.0);
            if rule.min.is_some_and(|min| number < min) || rule.max.is_some_and(|max| number > max)
            {
                problems.push(Problem {
                    level: "error".to_owned(),
                    path: rule.key.to_owned(),
                    message: format!(
                        "must be between {} and {}. Got {}.",
                        rule.min
                            .map(|min| number_text(&Value::from(min)))
                            .unwrap_or_else(|| "-inf".to_owned()),
                        rule.max
                            .map(|max| number_text(&Value::from(max)))
                            .unwrap_or_else(|| "inf".to_owned()),
                        number_text(value)
                    ),
                });
                continue;
            }
            if rule.whole && value.as_f64().is_some_and(|number| number.fract() != 0.0) {
                problems.push(Problem {
                    level: "error".to_owned(),
                    path: rule.key.to_owned(),
                    message: format!("must be a whole number. Got {}.", number_text(value)),
                });
                continue;
            }
        }
        if rule.lock
            && kind == "string"
            && let Value::String(only) = value
            && let Err(error) = helper::validate_only(only)
        {
            problems.push(Problem {
                level: "error".to_owned(),
                path: rule.key.to_owned(),
                message: error
                    .strip_prefix("helper.only ")
                    .unwrap_or(&error)
                    .to_owned(),
            });
        }
    }
    walk(config, "", &mut problems);
    problems
}

fn walk(node: &Value, prefix: &str, problems: &mut Vec<Problem>) {
    let Some(map) = node.as_object() else {
        return;
    };
    for (key, value) in map {
        let here = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if here == "version" || FREE_FORM.contains(&here.as_str()) || is_known_path(&here) {
            continue;
        }
        let known = SCHEMA
            .iter()
            .any(|rule| rule.key.starts_with(&format!("{here}.")));
        if known && value.is_object() {
            walk(value, &here, problems);
        } else {
            problems.push(Problem {
                level: "warn".to_owned(),
                path: here,
                message: "unknown setting, ignored.".to_owned(),
            });
        }
    }
}

/// Loads the defaults, the global file and the project file, and reports problems.
pub fn load(cwd: &Path, global: &Path) -> Result<Loaded, Fail> {
    let where_ = files(cwd, global);
    let global_config = read_json(Some(&where_.global))?;
    let local_config = read_json(where_.local.as_deref())?;
    let defaults = defaults();
    let mut effective = merge(&merge(&defaults, &global_config), &local_config);
    let mut problems = Vec::new();

    for (section, default_value) in defaults.as_object().expect("defaults are an object") {
        if !default_value.is_object() {
            continue;
        }
        if effective.get(section).is_some_and(Value::is_object) {
            continue;
        }
        let owner = if is_plain(global_config.get(section)) {
            global_config
                .get(section)
                .cloned()
                .unwrap_or_else(|| json!({}))
        } else {
            json!({})
        };
        effective
            .as_object_mut()
            .expect("effective is an object")
            .insert(section.clone(), merge(default_value, &owner));
        problems.push(Problem {
            level: "error".to_owned(),
            path: section.clone(),
            message:
                "must be an object, so the value from the global config or the defaults applies."
                    .to_owned(),
        });
    }

    let empty_helper = json!({});
    let owner = merge(
        defaults.get("helper").unwrap_or(&empty_helper),
        global_config
            .get("helper")
            .filter(|value| value.is_object())
            .unwrap_or(&empty_helper),
    );
    if let Some(local_helper) = local_config.get("helper") {
        let keys: Vec<String> = match local_helper.as_object() {
            Some(map) => map.keys().cloned().collect(),
            None => vec![String::new()],
        };
        for key in keys {
            problems.push(Problem {
                level: "error".to_owned(),
                path: if key.is_empty() {
                    "helper".to_owned()
                } else {
                    format!("helper.{key}")
                },
                message: "is the owner's limit on helpers, so it is read only from the global config. Set it with --global.".to_owned(),
            });
        }
    }
    effective
        .as_object_mut()
        .expect("effective is an object")
        .insert("helper".to_owned(), owner);

    problems.extend(validate(&effective));

    for dotted in SHELL_COMMANDS {
        let Some(local_value) = get_path(&local_config, dotted) else {
            continue;
        };
        let _ = local_value;
        let replacement = get_path(&global_config, dotted)
            .or_else(|| get_path(&defaults, dotted))
            .cloned()
            .unwrap_or(Value::Null);
        set_path(&mut effective, dotted, replacement);
        problems.push(Problem {
            level: "error".to_owned(),
            path: dotted.to_owned(),
            message: "is a shell command, so it is read only from the global config. Set it with --global.".to_owned(),
        });
    }

    if let Some(ceiling) = effective
        .get("helper")
        .and_then(|helper| helper.get("ceiling"))
        .filter(|value| value.as_f64().is_some_and(|number| number != 0.0))
        .and_then(Value::as_f64)
    {
        let at_once = effective
            .get("subagents")
            .and_then(|subagents| subagents.get("atOnce"))
            .and_then(Value::as_f64);
        if let Some(at_once) = at_once.filter(|at_once| *at_once > ceiling) {
            problems.push(Problem {
                level: "warn".to_owned(),
                path: "subagents.atOnce".to_owned(),
                message: format!(
                    "is {}, above the ceiling of {} in helper.ceiling, so {} applies.",
                    number_text(&Value::from(at_once)),
                    number_text(&Value::from(ceiling)),
                    number_text(&Value::from(ceiling))
                ),
            });
            set_path(
                &mut effective,
                "subagents.atOnce",
                Value::from(ceiling as i64),
            );
        }
    }

    Ok(Loaded {
        defaults,
        global: global_config,
        local: local_config,
        effective,
        files: where_,
        problems,
    })
}

/// What a setting would be without this project's own file.
pub fn usual_value(cwd: &Path, global: &Path, dotted: &str) -> Result<Option<Value>, Fail> {
    let loaded = load(cwd, global)?;
    Ok(get_path(&merge(&loaded.defaults, &loaded.global), dotted).cloned())
}

fn live_options(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .map(|options| {
            options
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The `target` object for an app's subagent tool, or null when the judge is not set.
pub fn target_for(effective: &Value, role: &str) -> Value {
    if role == "review" || role == "fallback" {
        let review = effective.get("review");
        let model = review.and_then(|review| {
            review.get(if role == "review" {
                "model"
            } else {
                "fallbackModel"
            })
        });
        let Some(model) = model.filter(|model| truthy(model)) else {
            return Value::Null;
        };
        let mut target = Map::new();
        target.insert("model".to_owned(), model.clone());
        if let Some(provider) = review
            .and_then(|review| review.get("provider"))
            .filter(|provider| truthy(provider))
        {
            target.insert("providerInstanceId".to_owned(), provider.clone());
        }
        if role == "review"
            && let Some(driver) = review
                .and_then(|review| review.get("driverKind"))
                .filter(|driver| truthy(driver))
        {
            target.insert("driverKind".to_owned(), driver.clone());
        }
        let options = live_options(review.and_then(|review| {
            review.get(if role == "review" {
                "options"
            } else {
                "fallbackOptions"
            })
        }));
        if !options.is_empty() {
            target.insert("options".to_owned(), Value::Object(options));
        }
        return Value::Object(target);
    }
    let node = effective.get(role);
    let mut target = Map::new();
    if let Some(provider) = node
        .and_then(|node| node.get("provider"))
        .filter(|provider| truthy(provider))
    {
        target.insert("providerInstanceId".to_owned(), provider.clone());
    }
    if let Some(model) = node
        .and_then(|node| node.get("model"))
        .filter(|model| truthy(model))
    {
        target.insert("model".to_owned(), model.clone());
    }
    let options = live_options(node.and_then(|node| node.get("options")));
    if !options.is_empty() {
        target.insert("options".to_owned(), Value::Object(options));
    }
    Value::Object(target)
}

/// How many times a fresh judge looks at a normal run.
pub fn judge_calls(effective: &Value) -> f64 {
    let passes = effective
        .get("polish")
        .and_then(|polish| polish.get("passes"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let rounds = effective
        .get("review")
        .and_then(|review| review.get("rounds"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    passes + rounds
}

/// `lite`, `medium`, `standard` or `custom`.
pub fn preset_of(effective: &Value) -> String {
    let defaults = defaults();
    for name in ["lite", "medium"] {
        if PRESET_KEYS.iter().all(|key| {
            get_path(effective, key) == PRESETS.get(name).and_then(|preset| preset.get(key))
        }) {
            return name.to_owned();
        }
    }
    if PRESET_KEYS
        .iter()
        .all(|key| get_path(effective, key) == get_path(&defaults, key))
    {
        return "standard".to_owned();
    }
    "custom".to_owned()
}

/// What a report compares a run against: the usual value unless a preset is on.
pub fn reported_usual(cwd: &Path, global: &Path, dotted: &str) -> Result<Option<Value>, Fail> {
    let loaded = load(cwd, global)?;
    if ["lite", "medium"].contains(&preset_of(&loaded.effective).as_str()) {
        return Ok(get_path(&loaded.defaults, dotted).cloned());
    }
    usual_value(cwd, global, dotted)
}

/// Writes one role into one layer; `lower` is the merged config beneath it.
pub fn apply_role(
    object: &mut Value,
    role: &str,
    provider: Option<&str>,
    model: Option<&str>,
    options: &Map<String, Value>,
    clear: bool,
    lower: &Value,
) -> Result<(), Fail> {
    let with_nulls = |given: &Map<String, Value>, dotted: &str| {
        let mut out = given.clone();
        if let Some(existing) = get_path(lower, dotted).and_then(Value::as_object) {
            for key in existing.keys() {
                if !out.contains_key(key) {
                    out.insert(key.clone(), Value::Null);
                }
            }
        }
        Value::Object(out)
    };
    match role {
        "review" => {
            if clear {
                return Err(Fail::new(
                    "The reviewer cannot be cleared. Turn it off with `100x config set review.enabled false --global`.",
                ));
            }
            if let Some(provider) = provider.filter(|provider| !provider.is_empty()) {
                set_path(
                    object,
                    "review.provider",
                    Value::String(provider.to_owned()),
                );
            }
            set_path(
                object,
                "review.model",
                model
                    .map(|model| Value::String(model.to_owned()))
                    .unwrap_or(Value::Null),
            );
            set_path(
                object,
                "review.options",
                with_nulls(options, "review.options"),
            );
        }
        "fallback" => {
            set_path(
                object,
                "review.fallbackModel",
                if clear {
                    Value::Null
                } else {
                    model
                        .map(|model| Value::String(model.to_owned()))
                        .unwrap_or(Value::Null)
                },
            );
            let empty = Map::new();
            set_path(
                object,
                "review.fallbackOptions",
                with_nulls(
                    if clear { &empty } else { options },
                    "review.fallbackOptions",
                ),
            );
        }
        base => {
            set_path(
                object,
                &format!("{base}.provider"),
                if clear {
                    Value::Null
                } else {
                    provider.map_or(Value::Null, |provider| Value::String(provider.to_owned()))
                },
            );
            set_path(
                object,
                &format!("{base}.model"),
                if clear {
                    Value::Null
                } else {
                    model.map_or(Value::Null, |model| Value::String(model.to_owned()))
                },
            );
            let empty = Map::new();
            set_path(
                object,
                &format!("{base}.options"),
                with_nulls(
                    if clear { &empty } else { options },
                    &format!("{base}.options"),
                ),
            );
        }
    }
    Ok(())
}

fn json_text(value: Option<&Value>) -> String {
    value
        .map(|value| serde_json::to_string(value).unwrap_or_default())
        .unwrap_or_else(|| "undefined".to_owned())
}

/// Runs `mutate` on one layer's file and writes it, refusing what a layer may not change.
pub fn write_scope(
    scope: &str,
    cwd: &Path,
    global: &Path,
    mutate: impl FnOnce(&mut Value) -> Result<(), Fail>,
) -> Result<PathBuf, Fail> {
    let where_ = files(cwd, global);
    let file = if scope == "global" {
        where_.global
    } else {
        where_.local.ok_or_else(|| {
            Fail::new("No project .100x folder found here. Run `100x init` first, or use --global.")
        })?
    };
    let mut current = read_json(Some(&file))?;
    let before = current.clone();
    mutate(&mut current)?;
    let changed = |dotted: &str| {
        get_path(&current, dotted).is_some()
            && json_text(get_path(&before, dotted)) != json_text(get_path(&current, dotted))
    };
    for dotted in SHELL_COMMANDS {
        if scope != "global" && changed(dotted) {
            return Err(Fail::new(format!(
                "{dotted} is a shell command, so it can only be set with --global."
            )));
        }
    }
    for dotted in GLOBAL_ONLY {
        if scope != "global" && changed(dotted) {
            return Err(Fail::new(format!(
                "{dotted} is the owner's limit on helpers, so it can only be set with --global."
            )));
        }
    }
    let problems = validate(&merge(&defaults(), &current))
        .into_iter()
        .filter(|problem| {
            problem.level == "error"
                && !(scope != "global"
                    && GLOBAL_ONLY
                        .iter()
                        .chain(SHELL_COMMANDS.iter())
                        .any(|dotted| problem.path == *dotted))
        })
        .collect::<Vec<_>>();
    if !problems.is_empty() {
        return Err(Fail::new(
            problems
                .iter()
                .map(|problem| format!("{} {}", problem.path, problem.message))
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    crate::jsonfile::write(&file, &current)?;
    Ok(file)
}

pub(super) fn parse_options(list: &[String]) -> Result<Map<String, Value>, Fail> {
    let mut out = Map::new();
    for item in list {
        let Some((id, raw)) = item.split_once('=') else {
            return Err(Fail::new(format!(
                "Option \"{item}\" must look like id=value, for example effort=max."
            )));
        };
        if id.is_empty() {
            return Err(Fail::new(format!(
                "Option \"{item}\" must look like id=value, for example effort=max."
            )));
        }
        let value = match raw {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::String(raw.to_owned()),
        };
        out.insert(id.to_owned(), value);
    }
    Ok(out)
}

pub(super) fn json_or_undefined(value: Option<&Value>) -> String {
    json_text(value)
}

pub(super) fn locale_number(value: f64) -> String {
    let text = number_text(&Value::from(value));
    let (sign, body) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    let (whole, fraction) = match body.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (body, None),
    };
    let mut out = String::new();
    for (index, c) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(fraction) = fraction {
        out.push('.');
        out.push_str(fraction);
    }
    format!("{sign}{out}")
}

#[cfg(test)]
mod tests;
