// Modified for Distill by Samuel Fajreldines, 2026.
//! The run facts, `.100x/run.json` (upstream `lib/runfile.mjs`, `100x run`).

use serde_json::{Map, Value, json};

use crate::runlog::lineup::lineup_problem;
use crate::{CmdResult, Ctx, Fail};

pub const USAGE: &str = "
100x run show [--json]
100x run set <key> <value>
100x run push <key> <value>
100x run unset <key>

Edits .100x/run.json, the facts about this run that `100x finish` checks and the report page shows.
A value is read as JSON when it parses (3, true, {\"a\":1}, [\"x\"]) and as plain text otherwise, so
`100x run set verdict ship` and `100x run set polishPasses 3` both work. A key that holds text keeps its text as typed.
`push` appends to a list and makes it when missing. Pushing a second must-not-break check turns a single one into a list of two.
A dotted key reaches inside objects and lists, for example review.status or mustNotBreak.0.status.
Once a run is solo (`100x run set mode solo`) the flag stays: only the owner takes it off, by editing run.json by hand.
Keys: title, pitch, verdict, verdictWhy, moment, url, runCmd, hero, tryFirst, mustNotBreak, review, polishPasses, features, nextAsks, ship, matrixSkipped, mode, lineup.
Examples
  100x run set verdict ship
  100x run set verdictWhy \"The core stage held attention for a full minute.\"
  100x run push tryFirst \"Tap the big button twenty times\"
  100x run set tryFirst '[\"Tap the big button twenty times\",\"Open the shop\"]'
  100x run push mustNotBreak '{\"kind\":\"screen-sizes\",\"status\":\"pass\",\"summary\":\"0 broken of 212 elements across 15 viewports\"}'
  100x run set review '{\"status\":\"unreviewed\",\"note\":\"review is off in config\"}'
";

/// The keys a person or agent writes. Everything else in run.json is computed by `100x finish`.
pub const RUN_KEYS: [&str; 18] = [
    "title",
    "pitch",
    "verdict",
    "verdictWhy",
    "moment",
    "url",
    "runCmd",
    "hero",
    "tryFirst",
    "mustNotBreak",
    "review",
    "polishPasses",
    "features",
    "nextAsks",
    "ship",
    "matrixSkipped",
    "mode",
    "lineup",
];

const LIST_KEYS: [&str; 4] = ["tryFirst", "nextAsks", "features", "mustNotBreak"];
const UNSAFE: [&str; 3] = ["__proto__", "constructor", "prototype"];
const VERDICT_WORDS: [&str; 3] = ["ship", "fine", "dud"];
const TEXT_KEYS: [&str; 13] = [
    "title",
    "pitch",
    "verdict",
    "verdictWhy",
    "moment",
    "url",
    "runCmd",
    "hero",
    "matrixSkipped",
    "tryFirst",
    "nextAsks",
    "mode",
    "lineup",
];
const SENTENCE_LISTS: [&str; 2] = ["tryFirst", "nextAsks"];

fn has<'a>(list: &'a [&str], key: &str) -> bool {
    list.contains(&key)
}

/// Legacy runs and registry rows used the verdict `wow` and the key `wow` for the signature moment.
pub fn modern(run: &Value) -> Value {
    let Value::Object(object) = run else {
        return run.clone();
    };
    let has_old = object.contains_key("wow");
    let old_verdict = object.get("verdict").and_then(Value::as_str) == Some("wow");
    if !old_verdict && !has_old {
        return run.clone();
    }
    let mut out = object.clone();
    if old_verdict {
        out.insert("verdict".to_owned(), Value::String("ship".to_owned()));
    }
    if has_old {
        if !out.contains_key("moment") {
            let moment = out.get("wow").cloned().unwrap_or(Value::Null);
            out.insert("moment".to_owned(), moment);
        }
        out.shift_remove("wow");
    }
    Value::Object(out)
}

fn current_key(key: &str) -> &str {
    if key == "wow" { "moment" } else { key }
}

/// The current name of a key a caller may have spelled with its legacy name.
pub fn canonical_key(dotted: &str) -> String {
    dotted
        .split('.')
        .enumerate()
        .map(|(at, key)| if at == 0 { current_key(key) } else { key })
        .collect::<Vec<_>>()
        .join(".")
}

fn list_words(key: &str) -> String {
    if key == "features" {
        r#"features is a list of features, each with a name and a cutHint. Add one with `100x run push features '{"name":"Prestige","cutHint":"delete src/prestige"}'`."#.to_owned()
    } else {
        format!(
            "{key} is a list. Add one with `100x run push {key} \"<one line>\"`, or write the whole list with `100x run set {key} '[\"first\",\"second\"]'`."
        )
    }
}

fn is_feature(value: &Value) -> bool {
    value.is_object()
}

fn is_feature_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(is_feature))
}

/// What a list key says when it holds the wrong thing.
pub fn list_problems(run: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    for key in SENTENCE_LISTS {
        if let Some(value) = run.get(key).filter(|value| !value.is_null())
            && !value.is_array()
        {
            problems.push(list_words(key));
        }
    }
    if let Some(value) = run.get("features").filter(|value| !value.is_null())
        && !is_feature_list(value)
    {
        problems.push(list_words("features"));
    }
    problems
}

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// A JSON number is a JavaScript number: a whole `3.0` is stored as `3`.
fn js_numbers(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float)
                if number.is_f64()
                    && float.fract() == 0.0
                    && float >= i64::MIN as f64
                    && float <= i64::MAX as f64 =>
            {
                Value::from(float as i64)
            }
            _ => Value::Number(number),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(js_numbers).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, js_numbers(value)))
                .collect(),
        ),
        other => other,
    }
}

/// A value is JSON when it parses as JSON. A key that holds text keeps its text as typed.
pub fn parse_value(dotted: &str, text: &str, push: bool) -> Value {
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Value::String(text.to_owned());
    };
    let first = dotted.split('.').next().unwrap_or(dotted);
    if !push
        && has(&SENTENCE_LISTS, dotted)
        && let Some(items) = parsed.as_array()
    {
        return Value::Array(
            items
                .iter()
                .map(|item| Value::String(js_string(&js_numbers(item.clone()))))
                .collect(),
        );
    }
    if has(&TEXT_KEYS, current_key(first)) && !parsed.is_string() {
        return Value::String(text.to_owned());
    }
    js_numbers(parsed)
}

fn keys_of(dotted: &str) -> Result<Vec<String>, Fail> {
    let mut keys: Vec<String> = dotted
        .split('.')
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .collect();
    if keys.is_empty() {
        return Err(Fail::new(
            "A key is needed, for example verdict or review.status.",
        ));
    }
    if keys.iter().any(|key| has(&UNSAFE, key)) {
        return Err(Fail::new(format!("The key \"{dotted}\" is not allowed.")));
    }
    keys[0] = current_key(&keys[0]).to_owned();
    if !has(&RUN_KEYS, &keys[0]) {
        return Err(Fail::new(format!(
            "Unknown key \"{}\". The keys are {}.",
            keys[0],
            RUN_KEYS.join(", ")
        )));
    }
    Ok(keys)
}

fn is_index(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_digit())
}

/// A list index as JavaScript reads one: `0`, or ASCII digits with no leading
/// zero. `01` and `+1` are ordinary keys, which an array does not serialize.
fn list_index(key: &str) -> Option<usize> {
    let bytes = key.as_bytes();
    if bytes.is_empty()
        || !bytes.iter().all(u8::is_ascii_digit)
        || (bytes.len() > 1 && bytes[0] == b'0')
    {
        return None;
    }
    key.parse::<usize>().ok()
}

/// The farthest index a list may reach. Upstream would build an array this long,
/// so a typo turns into a memory spike there; here it is refused.
const MAX_LIST_INDEX: usize = 1000;

fn list_too_far(index: usize, dotted: &str) -> Fail {
    Fail::new(format!(
        "\"{dotted}\" reaches list index {index}, and a list may only reach {MAX_LIST_INDEX}."
    ))
}

#[derive(Clone, Copy)]
enum PathNode<'a> {
    Known(&'a Value),
    FreshArray,
    FreshObject,
}

fn fresh_node(next_key: &str) -> PathNode<'static> {
    if is_index(next_key) {
        PathNode::FreshArray
    } else {
        PathNode::FreshObject
    }
}

/// Whether the write shows in run.json: `None` when it does, the key where it
/// stops showing otherwise. Upstream attaches a non-index key to the array
/// itself, which JSON does not serialize, but it still creates the containers
/// on the way there.
fn path_visible(run: &Value, keys: &[String], dotted: &str) -> Result<Option<usize>, Fail> {
    let mut node = PathNode::Known(run);
    for (position, key) in keys.iter().enumerate() {
        let last = position + 1 == keys.len();
        match node {
            PathNode::Known(Value::Array(items)) => {
                let Some(index) = list_index(key) else {
                    return Ok(Some(position));
                };
                if index > MAX_LIST_INDEX {
                    return Err(list_too_far(index, dotted));
                }
                if last {
                    return Ok(None);
                }
                node = match items.get(index) {
                    Some(child) if child.is_object() || child.is_array() => PathNode::Known(child),
                    _ => fresh_node(&keys[position + 1]),
                };
            }
            PathNode::FreshArray => {
                let Some(index) = list_index(key) else {
                    return Ok(Some(position));
                };
                if index > MAX_LIST_INDEX {
                    return Err(list_too_far(index, dotted));
                }
                if last {
                    return Ok(None);
                }
                node = fresh_node(&keys[position + 1]);
            }
            PathNode::Known(Value::Object(map)) => {
                if last {
                    return Ok(None);
                }
                node = match map.get(key) {
                    Some(child) if child.is_object() || child.is_array() => PathNode::Known(child),
                    _ => fresh_node(&keys[position + 1]),
                };
            }
            PathNode::FreshObject => {
                if last {
                    return Ok(None);
                }
                node = fresh_node(&keys[position + 1]);
            }
            PathNode::Known(_) => return Ok(None),
        }
    }
    Ok(None)
}

/// Creates the containers up to the key where a write stops showing, as
/// upstream does while it walks the key.
fn create_ancestors(run: &mut Value, keys: &[String]) {
    let mut node = run;
    for pair in keys.windows(2) {
        node = container(node, &pair[0], &pair[1]);
    }
}

fn check(keys: &[String], value: &Value) -> Result<(), Fail> {
    if keys.len() > 1 {
        return Ok(());
    }
    let key = keys[0].as_str();
    match key {
        "verdict" => {
            if !value.as_str().is_some_and(|word| has(&VERDICT_WORDS, word)) {
                return Err(Fail::new(format!(
                    "verdict must be one of {}.",
                    VERDICT_WORDS.join(", ")
                )));
            }
        }
        "polishPasses" => {
            if !value
                .as_f64()
                .is_some_and(|count| count.fract() == 0.0 && count >= 0.0)
            {
                return Err(Fail::new(
                    "polishPasses must be a whole number, for example 3.",
                ));
            }
        }
        "mode" => {
            if !value
                .as_str()
                .is_some_and(|mode| matches!(mode, "mockup" | "solo"))
            {
                return Err(Fail::new(
                    "mode can only be mockup or solo. A normal run has no mode.",
                ));
            }
        }
        "lineup" => {
            if let Some(problem) = lineup_problem(value) {
                return Err(Fail::new(problem));
            }
        }
        _ => {}
    }
    if has(&SENTENCE_LISTS, key) && !value.is_array() {
        return Err(Fail::new(list_words(key)));
    }
    if key == "features" && !is_feature_list(value) {
        return Err(Fail::new(list_words(key)));
    }
    Ok(())
}

fn new_container(next_key: &str) -> Value {
    if is_index(next_key) {
        Value::Array(Vec::new())
    } else {
        Value::Object(Map::new())
    }
}

fn container<'a>(parent: &'a mut Value, key: &str, next_key: &str) -> &'a mut Value {
    if let Value::Object(map) = parent {
        let entry = map.entry(key.to_owned()).or_insert(Value::Null);
        if !entry.is_object() && !entry.is_array() {
            *entry = new_container(next_key);
        }
        return entry;
    }
    if parent.is_array() {
        let Some(index) = list_index(key) else {
            return parent;
        };
        let Value::Array(items) = parent else {
            unreachable!("a value that is an array stays an array")
        };
        if index < items.len() {
            if !items[index].is_object() && !items[index].is_array() {
                items[index] = new_container(next_key);
            }
            return &mut items[index];
        }
        while items.len() < index {
            items.push(Value::Null);
        }
        items.push(new_container(next_key));
        return items.last_mut().expect("an item was just pushed");
    }
    *parent = Value::Object(Map::new());
    container(parent, key, next_key)
}

fn child<'a>(parent: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match parent {
        Value::Object(map) => map.get_mut(key),
        Value::Array(items) => list_index(key).and_then(|at| items.get_mut(at)),
        _ => None,
    }
}

fn set_child(parent: &mut Value, key: &str, value: Value) {
    match parent {
        Value::Object(map) => {
            map.insert(key.to_owned(), value);
        }
        Value::Array(items) => {
            if let Some(index) = list_index(key) {
                while items.len() < index {
                    items.push(Value::Null);
                }
                if index == items.len() {
                    items.push(value);
                } else {
                    items[index] = value;
                }
            }
        }
        _ => {
            *parent = Value::Object(Map::new());
            set_child(parent, key, value);
        }
    }
}

pub fn set_path(run: &mut Value, dotted: &str, value: Value) -> Result<(), Fail> {
    let keys = keys_of(dotted)?;
    if let Some(hidden) = path_visible(run, &keys, dotted)? {
        create_ancestors(run, &keys[..=hidden]);
        return Ok(());
    }
    let checked = if keys.len() == 1 && keys[0] == "verdict" {
        modern(&json!({ "verdict": value }))
            .get("verdict")
            .cloned()
            .unwrap_or(Value::Null)
    } else {
        value
    };
    check(&keys, &checked)?;
    let mut node = run;
    for pair in keys.windows(2) {
        node = container(node, &pair[0], &pair[1]);
    }
    set_child(node, keys.last().expect("keys is not empty"), checked);
    Ok(())
}

pub fn push_path(run: &mut Value, dotted: &str, value: Value) -> Result<(), Fail> {
    let keys = keys_of(dotted)?;
    if let Some(hidden) = path_visible(run, &keys, dotted)? {
        create_ancestors(run, &keys[..=hidden]);
        return Ok(());
    }
    let mut node = run;
    for pair in keys.windows(2) {
        node = container(node, &pair[0], &pair[1]);
    }
    let last = keys.last().expect("keys is not empty");
    if keys.len() == 1 && last == "features" && !is_feature(&value) {
        return Err(Fail::new(list_words(last)));
    }
    let current = child(node, last).cloned();
    match current {
        None => {
            if keys.len() == 1 && !has(&LIST_KEYS, last) {
                return Err(Fail::new(format!(
                    "{dotted} is not a list, so nothing can be pushed onto it. Use set."
                )));
            }
            set_child(node, last, Value::Array(vec![value]));
        }
        Some(Value::Array(mut items)) => {
            items.push(value);
            set_child(node, last, Value::Array(items));
        }
        Some(Value::Object(current)) if keys.len() == 1 && last == "mustNotBreak" => {
            set_child(node, last, json!([current, value]));
        }
        Some(_) => {
            return Err(Fail::new(format!(
                "{dotted} is not a list, so nothing can be pushed onto it. Use set to replace it."
            )));
        }
    }
    Ok(())
}

pub fn unset_path(run: &mut Value, dotted: &str) -> Result<bool, Fail> {
    let keys = keys_of(dotted)?;
    let mut node = run;
    for key in &keys[..keys.len() - 1] {
        node = match child(node, key) {
            Some(next) if next.is_object() || next.is_array() => next,
            _ => return Ok(false),
        };
    }
    let last = keys.last().expect("keys is not empty");
    match node {
        Value::Object(map) => Ok(map.shift_remove(last).is_some()),
        Value::Array(items) => match list_index(last) {
            Some(index) if index < items.len() => {
                items.remove(index);
                Ok(true)
            }
            _ => Ok(false),
        },
        _ => Ok(false),
    }
}

fn unquote(value: &str) -> String {
    let text = value.trim();
    if let (Some(first), Some(last)) = (text.chars().next(), text.chars().last())
        && (first == '"' || first == '\'')
        && last == first
        && text.len() >= 2
    {
        return text[1..text.len() - 1].to_owned();
    }
    text.to_owned()
}

/// The solo flag is one way for the life of a run.
fn refuse_mode_change(run: &Value, key: &str, value: Option<&str>) -> Result<(), Fail> {
    let solo = run.get("mode").and_then(Value::as_str) == Some("solo");
    // `keys_of` drops empty segments, so `.mode` and `mode.` reach the flag as `mode`.
    let keys: Vec<&str> = key.split('.').filter(|part| !part.is_empty()).collect();
    let is_mode = keys.first() == Some(&"mode");
    if !is_mode || !solo {
        return Ok(());
    }
    if keys.as_slice() == ["mode"] && value.is_some_and(|value| unquote(value) == "solo") {
        return Ok(());
    }
    Err(Fail::new(
        "This is a solo run, and the solo flag stays for the life of the run. Taking it off is the owner's call, made by editing .100x/run.json by hand. Nothing in a solo run may start another model.",
    ))
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let root = crate::project::require_root(&ctx.cwd, &ctx.global)?;
    let sub = argv.first().map(String::as_str).unwrap_or("show");
    let rest = argv.get(1..).unwrap_or(&[]);

    if sub == "show" {
        let mut run = crate::project::read_run(&root)?;
        if run.is_null() {
            run = Value::Object(Map::new());
        }
        let text = if rest.iter().any(|arg| arg == "--json") {
            serde_json::to_string(&run)
        } else {
            serde_json::to_string_pretty(&run)
        }
        .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
        return Ok(0);
    }
    if !matches!(sub, "set" | "push" | "unset") {
        return Err(Fail::new(format!(
            "unknown run command \"{sub}\". Use show, set, push or unset."
        )));
    }
    let Some(key) = rest.first() else {
        return Err(Fail::new(format!(
            "Usage: 100x run {sub} <key>{}",
            if sub == "unset" { "" } else { " <value>" }
        )));
    };
    let mut run = crate::project::read_run(&root)?;
    if run.is_null() {
        run = Value::Object(Map::new());
    }
    let words = rest.get(1..).unwrap_or(&[]);
    let canonical = canonical_key(key);
    let value_text = if sub == "unset" {
        None
    } else {
        Some(words.join(" "))
    };
    refuse_mode_change(&run, &canonical, value_text.as_deref())?;

    if sub == "unset" {
        if !unset_path(&mut run, key)? {
            ctx.say(format!("{canonical} was not set"));
        } else {
            crate::project::write_run(&root, &run)?;
            ctx.say(format!("removed {canonical}"));
        }
        return Ok(0);
    }
    if words.is_empty() {
        return Err(Fail::new(format!("Usage: 100x run {sub} <key> <value>")));
    }
    let value = parse_value(key, &words.join(" "), sub == "push");
    if sub == "set" {
        set_path(&mut run, key, value)?;
    } else {
        push_path(&mut run, key, value)?;
    }
    crate::project::write_run(&root, &run)?;
    ctx.say(format!(
        "{} {canonical}",
        if sub == "set" { "set" } else { "pushed onto" }
    ));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::cli::tests::run_in;

    fn setup(temp: &tempfile::TempDir) -> std::path::PathBuf {
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join(".100x")).expect("project");
        project
    }

    fn read_run_file(project: &Path) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(project.join(".100x/run.json")).expect("run.json"),
        )
        .expect("json")
    }

    #[test]
    fn set_keeps_numbers_and_words_as_the_right_types_and_text_keys_stay_text() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        for args in [
            vec!["run", "set", "verdict", "ship"],
            vec!["run", "set", "polishPasses", "3"],
            vec!["run", "set", "title", "2048"],
            vec![
                "run",
                "set",
                "pitch",
                "An",
                "idle",
                "game",
                "about",
                "a",
                "lighthouse.",
            ],
        ] {
            let (code, _, err) = run_in(&project, &global, &args);
            assert_eq!(code, 0, "{args:?}: {err}");
        }
        let run = read_run_file(&project);
        assert_eq!(run.get("verdict").and_then(Value::as_str), Some("ship"));
        assert_eq!(run.get("polishPasses").and_then(Value::as_u64), Some(3));
        assert_eq!(run.get("title").and_then(Value::as_str), Some("2048"));
        assert_eq!(
            run.get("pitch").and_then(Value::as_str),
            Some("An idle game about a lighthouse.")
        );
    }

    #[test]
    fn a_whole_number_written_with_a_decimal_point_is_stored_as_an_integer() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "polishPasses", "3.0"]).0,
            0
        );
        let run = read_run_file(&project);
        assert_eq!(run.get("polishPasses").and_then(Value::as_u64), Some(3));
        let text = std::fs::read_to_string(project.join(".100x/run.json")).expect("run.json text");
        assert!(text.contains("\"polishPasses\": 3"), "{text}");
    }

    #[test]
    fn the_old_verdict_and_moment_spellings_store_and_print_the_new_words() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "verdict", "wow"]).0,
            0
        );
        assert_eq!(
            run_in(
                &project,
                &global,
                &[
                    "run",
                    "set",
                    "wow",
                    "The first tap lights the whole screen."
                ]
            )
            .0,
            0
        );
        let run = read_run_file(&project);
        assert_eq!(run.get("verdict").and_then(Value::as_str), Some("ship"));
        assert_eq!(
            run.get("moment").and_then(Value::as_str),
            Some("The first tap lights the whole screen.")
        );
        assert!(!run.as_object().expect("object").contains_key("wow"));
        let (_, shown, _) = run_in(&project, &global, &["run", "show", "--json"]);
        assert!(shown.contains("\"moment\""));
        assert!(!shown.contains("\"wow\""));
        assert_eq!(run_in(&project, &global, &["run", "unset", "wow"]).0, 0);
        assert!(
            !read_run_file(&project)
                .as_object()
                .expect("object")
                .contains_key("moment")
        );
    }

    #[test]
    fn a_run_json_that_no_longer_parses_says_how_to_start_a_fresh_one() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        std::fs::write(project.join(".100x/run.json"), "{ \"title\": ").expect("write");
        let (code, _, err) = run_in(&project, &global, &["run", "set", "title", "Tip splitter"]);
        assert_ne!(code, 0);
        assert!(err.contains("Invalid JSON in"), "{err}");
        assert!(err.contains("run.json.bad"), "{err}");
        std::fs::rename(
            project.join(".100x/run.json"),
            project.join(".100x/run.json.bad"),
        )
        .expect("rename");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "title", "Tip splitter"]).0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("title").and_then(Value::as_str),
            Some("Tip splitter")
        );
    }

    #[test]
    fn set_refuses_a_verdict_outside_the_three_words_a_bad_pass_count_and_a_key_that_does_not_exist()
     {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        let (_, _, err) = run_in(&project, &global, &["run", "set", "verdict", "great"]);
        assert!(err.contains("verdict must be one of ship, fine, dud"));
        let (_, _, err) = run_in(&project, &global, &["run", "set", "polishPasses", "three"]);
        assert!(err.contains("polishPasses must be a whole number"));
        let (code, _, err) = run_in(&project, &global, &["run", "set", "verdit", "ship"]);
        assert_eq!(code, 1);
        assert!(err.contains("Unknown key \"verdit\". The keys are title, pitch, verdict"));
        let (_, _, err) = run_in(
            &project,
            &global,
            &["run", "set", "review.__proto__.x", "1"],
        );
        assert!(err.contains("is not allowed"));
    }

    #[test]
    fn mode_takes_mockup_and_solo_and_the_solo_flag_stays() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "mode", "mockup"]).0,
            0
        );
        let (_, _, err) = run_in(&project, &global, &["run", "set", "mode", "fast"]);
        assert!(err.contains("mode can only be mockup"));
        assert_eq!(
            run_in(&project, &global, &["run", "set", "mode", "solo"]).0,
            0
        );
        for args in [
            vec!["run", "unset", "mode"],
            vec!["run", "set", "mode", "mockup"],
        ] {
            let (code, _, err) = run_in(&project, &global, &args);
            assert_eq!(code, 1, "{args:?}");
            assert!(err.contains("the solo flag stays"), "{err}");
        }
        assert_eq!(
            read_run_file(&project).get("mode").and_then(Value::as_str),
            Some("solo")
        );
    }

    #[test]
    fn a_leading_dot_cannot_take_the_solo_flag_off() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "mode", "solo"]).0,
            0
        );
        for args in [
            vec!["run", "set", ".mode", "mockup"],
            vec!["run", "unset", ".mode"],
        ] {
            let (code, _, err) = run_in(&project, &global, &args);
            assert_eq!(code, 1, "{args:?}");
            assert!(err.contains("the solo flag stays"), "{err}");
        }
        assert_eq!(
            read_run_file(&project).get("mode").and_then(Value::as_str),
            Some("solo")
        );
    }

    #[test]
    fn a_leading_dot_still_spells_the_key_itself_on_a_normal_run() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        let (code, out, _) = run_in(&project, &global, &["run", "set", ".mode", "mockup"]);
        assert_eq!(code, 0);
        assert!(out.contains("set .mode"), "{out}");
        assert_eq!(
            read_run_file(&project).get("mode").and_then(Value::as_str),
            Some("mockup")
        );
    }

    #[test]
    fn dotted_keys_reach_inside_objects_and_lists_and_push_builds_lists() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        for args in [
            vec!["run", "set", "review.status", "reviewed"],
            vec!["run", "set", "review.model", "muse-wonder-1.0"],
            vec!["run", "push", "tryFirst", "Tap once"],
            vec!["run", "push", "tryFirst", "20"],
            vec![
                "run",
                "push",
                "features",
                "{\"name\":\"Prestige\",\"cutHint\":\"delete src/prestige\"}",
            ],
            vec![
                "run",
                "set",
                "features.0.cutHint",
                "delete src/prestige and its import",
            ],
        ] {
            assert_eq!(run_in(&project, &global, &args).0, 0, "{args:?}");
        }
        let run = read_run_file(&project);
        assert_eq!(
            run.get("review"),
            Some(&json!({"status": "reviewed", "model": "muse-wonder-1.0"}))
        );
        assert_eq!(run.get("tryFirst"), Some(&json!(["Tap once", "20"])));
        assert_eq!(
            run.get("features"),
            Some(&json!([{"name": "Prestige", "cutHint": "delete src/prestige and its import"}]))
        );
        let (_, _, err) = run_in(&project, &global, &["run", "push", "title", "x"]);
        assert!(err.contains("is not a list") || err.contains("Usage"));
    }

    #[test]
    fn a_whole_list_of_steps_is_set_as_json_and_a_lone_sentence_is_turned_away() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(
                &project,
                &global,
                &[
                    "run",
                    "set",
                    "tryFirst",
                    "[\"Tap once\", \"Rotate the phone\"]"
                ]
            )
            .0,
            0
        );
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "nextAsks", "[2048, \"Daily rewards\"]"]
            )
            .0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("tryFirst"),
            Some(&json!(["Tap once", "Rotate the phone"]))
        );
        assert_eq!(
            read_run_file(&project).get("nextAsks"),
            Some(&json!(["2048", "Daily rewards"]))
        );
        let (code, _, err) = run_in(&project, &global, &["run", "set", "tryFirst", "Tap once"]);
        assert_eq!(code, 1);
        assert!(
            err.contains("tryFirst is a list. Add one with `100x run push tryFirst"),
            "{err}"
        );
        assert_eq!(
            read_run_file(&project).get("tryFirst"),
            Some(&json!(["Tap once", "Rotate the phone"]))
        );
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "tryFirst.0", "Tap twice"]
            )
            .0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("tryFirst"),
            Some(&json!(["Tap twice", "Rotate the phone"]))
        );
    }

    #[test]
    fn features_are_named_features_and_pushing_a_second_check_makes_a_list_of_two() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        let first = "{\"name\":\"Prestige\",\"cutHint\":\"delete src/prestige\"}";
        assert_eq!(
            run_in(&project, &global, &["run", "push", "features", first]).0,
            0
        );
        let (_, _, err) = run_in(&project, &global, &["run", "push", "features", "Prestige"]);
        assert!(err.contains("features is a list of features, each with a name and a cutHint"));
        assert_eq!(
            run_in(&project, &global, &["run", "set", "features", "none"]).0,
            1
        );
        assert_eq!(
            run_in(&project, &global, &["run", "set", "features", "[]"]).0,
            0
        );
        assert_eq!(
            run_in(&project, &global, &["run", "set", "mustNotBreak", "{\"kind\":\"screen-sizes\",\"status\":\"pass\",\"summary\":\"0 broken of 212\"}"]).0,
            0
        );
        assert!(
            !read_run_file(&project)
                .get("mustNotBreak")
                .expect("check")
                .is_array()
        );
        assert_eq!(
            run_in(&project, &global, &["run", "push", "mustNotBreak", "{\"kind\":\"game-economy\",\"status\":\"pass\",\"summary\":\"9 of 9 milestones\"}"]).0,
            0
        );
        let kinds: Vec<String> = read_run_file(&project)
            .get("mustNotBreak")
            .and_then(Value::as_array)
            .expect("list")
            .iter()
            .filter_map(|check| check.get("kind").and_then(Value::as_str).map(str::to_owned))
            .collect();
        assert_eq!(kinds, ["screen-sizes", "game-economy"]);
    }

    #[test]
    fn an_index_past_the_end_pads_the_list_with_null_as_upstream() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "tryFirst", "[\"Tap once\", \"Rotate\"]"]
            )
            .0,
            0
        );
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "tryFirst.4", "Tap twice"]
            )
            .0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("tryFirst"),
            Some(&json!(["Tap once", "Rotate", null, null, "Tap twice"]))
        );
    }

    #[test]
    fn a_sentence_list_converts_items_with_javascript_string() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "tryFirst", "[1.0]"]).0,
            0
        );
        assert_eq!(read_run_file(&project).get("tryFirst"), Some(&json!(["1"])));
        let wrapped = json!([[null, 1.0]]).to_string();
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "tryFirst", wrapped.as_str()]
            )
            .0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("tryFirst"),
            Some(&json!([",1"]))
        );
    }

    #[test]
    fn an_index_above_1000_is_refused_with_a_clear_message() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "tryFirst", "[\"Tap once\"]"]
            )
            .0,
            0
        );
        let (code, _, err) = run_in(&project, &global, &["run", "set", "tryFirst.1001", "x"]);
        assert_eq!(code, 1);
        assert!(err.contains("1000"), "{err}");
        assert_eq!(
            read_run_file(&project).get("tryFirst"),
            Some(&json!(["Tap once"]))
        );
        let (code, _, err) = run_in(
            &project,
            &global,
            &["run", "set", "review.x.4000000000.y", "boom"],
        );
        assert_eq!(code, 1);
        assert!(err.contains("1000"), "{err}");
        assert!(
            !read_run_file(&project).get("review").is_some_and(|review| {
                review
                    .get("x")
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.len() > 1)
            })
        );
    }

    #[test]
    fn a_non_numeric_key_on_a_list_leaves_the_run_unchanged() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        let feature = "{\"name\":\"Prestige\",\"cutHint\":\"delete src/prestige\"}";
        assert_eq!(
            run_in(&project, &global, &["run", "push", "features", feature]).0,
            0
        );
        let before = read_run_file(&project);
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "features.cutHint.x", "y"]
            )
            .0,
            0
        );
        assert_eq!(read_run_file(&project), before);
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "push", "features.cutHint.z", "w"]
            )
            .0,
            0
        );
        assert_eq!(read_run_file(&project), before);
    }

    #[test]
    fn only_a_canonical_whole_number_is_a_list_index() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "ship.+1", "q"]).0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("ship"),
            Some(&json!({ "+1": "q" })),
            "a signed key names an object key"
        );
        assert_eq!(
            run_in(&project, &global, &["run", "set", "review.x.01.y", "z"]).0,
            0
        );
        assert_eq!(
            read_run_file(&project).get("review"),
            Some(&json!({ "x": [] })),
            "a padded index makes the array but not the item"
        );
        for step in ["Tap once", "Rotate the phone"] {
            assert_eq!(
                run_in(&project, &global, &["run", "push", "tryFirst", step]).0,
                0
            );
        }
        let before = read_run_file(&project);
        assert_eq!(
            run_in(&project, &global, &["run", "set", "tryFirst.01", "x"]).0,
            0
        );
        assert_eq!(read_run_file(&project), before);
        let (_, out, _) = run_in(&project, &global, &["run", "unset", "tryFirst.01"]);
        assert!(out.contains("was not set"), "{out}");
        assert_eq!(read_run_file(&project), before);
        assert_eq!(
            run_in(&project, &global, &["run", "set", "tryFirst.+1", "x"]).0,
            0
        );
        assert_eq!(read_run_file(&project), before);
    }

    #[test]
    fn unset_removes_a_key_and_says_when_there_was_nothing_to_remove() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(
                &project,
                &global,
                &["run", "set", "url", "http://127.0.0.1:5173"]
            )
            .0,
            0
        );
        let (_, out, _) = run_in(&project, &global, &["run", "unset", "url"]);
        assert!(out.contains("removed url"));
        let (_, out, _) = run_in(&project, &global, &["run", "unset", "url"]);
        assert!(out.contains("url was not set"));
    }

    #[test]
    fn run_set_lineup_keeps_the_text_as_typed_and_turns_away_what_would_break_the_line() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = setup(&temp);
        let global = temp.path().join("global");
        assert_eq!(
            run_in(&project, &global, &["run", "set", "lineup", "80"]).0,
            0
        );
        assert_eq!(
            read_run_file(&project)
                .get("lineup")
                .and_then(Value::as_str),
            Some("80")
        );
        let too_long = "x".repeat(super::super::lineup::LINEUP_MAX + 1);
        let (code, _, err) = run_in(
            &project,
            &global,
            &["run", "set", "lineup", too_long.as_str()],
        );
        assert_eq!(code, 1);
        assert!(err.contains("101 characters, and 100 is the most"));
        assert_eq!(
            read_run_file(&project)
                .get("lineup")
                .and_then(Value::as_str),
            Some("80")
        );
        assert_eq!(
            run_in(
                &project,
                &global,
                &[
                    "run",
                    "set",
                    "lineup",
                    "80% Sonnet-med,",
                    "20%",
                    "Sonnet-max"
                ]
            )
            .0,
            0
        );
        assert_eq!(
            read_run_file(&project)
                .get("lineup")
                .and_then(Value::as_str),
            Some("80% Sonnet-med, 20% Sonnet-max")
        );
    }
}
