// Modified for Distill by Samuel Fajreldines, 2026.
//! How a shots run reached its states, saved for a later judge (upstream `lib/recipe.mjs`).

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The text that replaces a value a step typed.
pub const NOT_SAVED: &str = "<value not saved>";

/// The first entry `Object.keys(step)` gives: an object's first key, `"0"` for
/// an array or a string, and nothing for other values. Upstream reads a step
/// through `Object.keys`, so a string step is indexed like a list of characters.
pub fn first_entry(step: &Value) -> Option<(String, Value)> {
    match step {
        Value::Object(object) => object
            .iter()
            .next()
            .map(|(key, value)| (key.clone(), value.clone())),
        Value::Array(items) => items.first().map(|value| ("0".to_owned(), value.clone())),
        Value::String(text) => text.encode_utf16().next().map(|unit| {
            (
                "0".to_owned(),
                Value::String(String::from_utf16_lossy(&[unit])),
            )
        }),
        _ => None,
    }
}

/// Keeps only the key each step runs, and hides what a `fill` or `type` typed.
pub fn redact_steps(steps: &[Value]) -> Vec<Value> {
    steps
        .iter()
        .map(|step| {
            let Some((key, value)) = first_entry(step) else {
                return json!({});
            };
            match key.as_str() {
                "fill" => {
                    let selector = match value.as_array() {
                        Some(pair) => pair.first().cloned().unwrap_or(Value::Null),
                        None => Value::String(NOT_SAVED.to_owned()),
                    };
                    let mut object = Map::new();
                    object.insert("fill".to_owned(), json!([selector, NOT_SAVED]));
                    Value::Object(object)
                }
                "type" => {
                    let mut object = Map::new();
                    object.insert("type".to_owned(), Value::String(NOT_SAVED.to_owned()));
                    Value::Object(object)
                }
                other => {
                    let mut object = Map::new();
                    object.insert(other.to_owned(), value);
                    Value::Object(object)
                }
            }
        })
        .collect()
}

/// How a step is named in a finding, without the value it typed.
pub fn step_label(step: &Value) -> String {
    let redacted = redact_steps(std::slice::from_ref(step));
    serde_json::to_string(&redacted[0]).unwrap_or_else(|_| "{}".to_owned())
}

/// The recipe a run leaves in `matrix.json`, or `None` when there is nothing to replay.
pub fn shots_recipe(
    steps: &[Value],
    init_script: Option<&str>,
    init_script_file: Option<&str>,
    wait_for: Option<&str>,
) -> Option<Value> {
    let mut recipe = Map::new();
    if !steps.is_empty() {
        recipe.insert("steps".to_owned(), Value::Array(redact_steps(steps)));
    }
    if let Some(script) = init_script {
        let digest = Sha256::digest(script.as_bytes());
        let sha256: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        recipe.insert(
            "initScript".to_owned(),
            json!({
                "file": init_script_file,
                "sha256": sha256,
                "bytes": script.len(),
            }),
        );
    }
    if let Some(wait) = wait_for.filter(|wait| !wait.is_empty()) {
        recipe.insert("waitFor".to_owned(), Value::String(wait.to_owned()));
    }
    if recipe.is_empty() {
        None
    } else {
        Some(Value::Object(recipe))
    }
}

/// The recipe written at the end of `matrix.md`.
pub fn recipe_lines(recipe: Option<&Value>) -> Vec<String> {
    let Some(recipe) = recipe.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut lines = vec![
        String::new(),
        "## How to reach these states".to_owned(),
        String::new(),
    ];
    if let Some(steps) = recipe.get("steps") {
        lines.push(format!(
            "Steps, as `100x shots --steps` took them. A value that a step typed is not saved, so type your own where it says \"{NOT_SAVED}\"."
        ));
        lines.push(String::new());
        lines.push("```json".to_owned());
        lines.push(serde_json::to_string(steps).unwrap_or_else(|_| "[]".to_owned()));
        lines.push("```".to_owned());
        lines.push(String::new());
    }
    if let Some(script) = recipe.get("initScript").and_then(Value::as_object) {
        let file = script.get("file").and_then(Value::as_str);
        let name = match file {
            Some(file) => format!("`{file}`"),
            None => "a file that was not named".to_owned(),
        };
        let bytes = script.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let sha = script
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let short: String = sha.chars().take(12).collect();
        lines.push(format!(
            "Init script: {name}, {bytes} bytes, sha256 {short}. Read the file, it is not copied here. A different hash means it changed after this run."
        ));
        lines.push(String::new());
    }
    if let Some(wait) = recipe.get("waitFor").and_then(Value::as_str) {
        if wait.chars().all(|character| character.is_ascii_digit()) {
            lines.push(format!(
                "Waited {wait} ms on the first screen of each size."
            ));
        } else {
            lines.push(format!(
                "Waited for `{wait}` on the first screen of each size."
            ));
        }
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fill_and_a_type_keep_their_selector_and_lose_their_value() {
        let steps = json!([
            {"click": "text=Sign in"},
            {"fill": ["#email", "me@example.com"]},
            {"type": "hunter2"},
            {"press": "Enter"},
            {"eval": "window.seed = 1"},
            {"shot": "inbox"}
        ]);
        let steps = steps.as_array().expect("array").clone();
        assert_eq!(
            Value::Array(redact_steps(&steps)),
            json!([
                {"click": "text=Sign in"},
                {"fill": ["#email", NOT_SAVED]},
                {"type": NOT_SAVED},
                {"press": "Enter"},
                {"eval": "window.seed = 1"},
                {"shot": "inbox"}
            ])
        );
        assert_eq!(steps[1]["fill"][1], json!("me@example.com"));
    }

    #[test]
    fn an_empty_fill_keeps_a_null_selector_as_upstream_indexing_does() {
        assert_eq!(
            Value::Array(redact_steps(&[json!({"fill": []})])),
            json!([{"fill": [null, NOT_SAVED]}])
        );
        assert_eq!(
            Value::Array(redact_steps(&[json!({"fill": "#email"})])),
            json!([{"fill": [NOT_SAVED, NOT_SAVED]}])
        );
    }

    #[test]
    fn a_step_that_is_not_an_object_is_indexed_like_object_keys() {
        assert_eq!(
            first_entry(&json!("abc")),
            Some(("0".to_owned(), json!("a")))
        );
        assert_eq!(
            first_entry(&json!(["first", "second"])),
            Some(("0".to_owned(), json!("first")))
        );
        assert_eq!(first_entry(&json!([])), None);
        assert_eq!(first_entry(&json!(5)), None);
        assert_eq!(step_label(&json!("abc")), r#"{"0":"a"}"#);
    }

    #[test]
    fn a_failed_step_is_named_without_its_typed_value() {
        assert_eq!(
            step_label(&json!({"fill": ["#password", "hunter2"]})),
            r##"{"fill":["#password","<value not saved>"]}"##
        );
        assert_eq!(
            step_label(&json!({"type": "hunter2"})),
            r#"{"type":"<value not saved>"}"#
        );
        assert_eq!(
            step_label(&json!({"click": "text=Go"})),
            r#"{"click":"text=Go"}"#
        );
    }

    #[test]
    fn the_init_script_is_saved_as_a_pointer_and_a_hash() {
        let script = "localStorage.setItem('token', 'abc123')";
        let recipe =
            shots_recipe(&[], Some(script), Some("seeds/late-game.js"), None).expect("recipe");
        let digest = Sha256::digest(script.as_bytes());
        let sha256: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            recipe,
            json!({
                "initScript": {
                    "file": "seeds/late-game.js",
                    "sha256": sha256,
                    "bytes": script.len()
                }
            })
        );
        let rendered = format!("{recipe} {}", recipe_lines(Some(&recipe)).join("\n"));
        assert!(!rendered.contains("abc123"));
        assert!(!rendered.contains("localStorage"));
    }

    #[test]
    fn a_run_with_nothing_to_replay_saves_no_recipe_and_says_nothing() {
        assert!(shots_recipe(&[], None, None, None).is_none());
        assert!(recipe_lines(None).is_empty());
    }

    #[test]
    fn the_recipe_is_written_for_a_reader() {
        let recipe = shots_recipe(
            &[
                json!({"click": "text=Upgrade"}),
                json!({"fill": ["#name", "Ada"]}),
            ],
            Some("x"),
            Some("seed.js"),
            Some("#game"),
        );
        let text = recipe_lines(recipe.as_ref()).join("\n");
        assert!(text.contains("## How to reach these states"));
        assert!(
            text.contains(r##"[{"click":"text=Upgrade"},{"fill":["#name","<value not saved>"]}]"##)
        );
        assert!(text.contains("Init script: `seed.js`, 1 bytes, sha256 "));
        assert!(text.contains("Read the file, it is not copied here."));
        assert!(text.contains("Waited for `#game` on the first screen of each size."));
        assert!(
            recipe_lines(shots_recipe(&[], None, None, Some("500")).as_ref())
                .join("\n")
                .contains("Waited 500 ms on the first screen of each size.")
        );
    }
}
