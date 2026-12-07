// Modified for Distill by Samuel Fajreldines, 2026.
//! What a judge may be started on, and how a shell judge is routed (upstream `lib/delegate.mjs`).

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::{Fail, config};

static FLAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)--(model|context)(?:\s|=)+([^\s]+)").expect("flag"));

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let clean: String = text
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_lowercase();
            (!clean.is_empty()).then_some(clean)
        }
        Value::Null | Value::Array(_) | Value::Object(_) => None,
        Value::Bool(value) => Some(value.to_string().to_lowercase()),
        Value::Number(value) => Some(value.to_string()),
    }
}

fn fold(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn is_effort(id: &str) -> bool {
    matches!(fold(id).as_str(), "reasoningeffort" | "effort")
}

fn is_window(id: &str) -> bool {
    matches!(fold(id).as_str(), "context" | "contextwindow")
}

fn names_cursor(provider: Option<&Value>) -> bool {
    matches!(provider, Some(Value::String(name)) if name.to_lowercase().contains("cursor"))
}

fn may_be_cursor(provider: Option<&Value>) -> bool {
    let Some(Value::String(name)) = provider else {
        return true;
    };
    let name = name.trim();
    if name.is_empty() {
        return true;
    }
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    !plain || name.to_lowercase().contains("cursor")
}

fn window_size(window: &str) -> Option<f64> {
    let (number, scale) = if let Some(number) = window
        .strip_suffix('k')
        .or_else(|| window.strip_suffix('K'))
    {
        (number, 1e3)
    } else if let Some(number) = window
        .strip_suffix('m')
        .or_else(|| window.strip_suffix('M'))
    {
        (number, 1e6)
    } else {
        (window, 1.0)
    };
    number.parse::<f64>().ok().map(|value| value * scale)
}

fn max_window(windows: &[String]) -> Option<(String, bool)> {
    for window in windows {
        match window_size(window) {
            None => return Some((window.clone(), false)),
            Some(size) if size >= 1e6 => return Some((window.clone(), true)),
            Some(_) => {}
        }
    }
    None
}

struct Asked {
    efforts: Vec<String>,
    windows: Vec<String>,
    odd: Vec<String>,
}

fn options_asked(options: Option<&Value>) -> Asked {
    let Some(Value::Object(options)) = options else {
        return Asked {
            efforts: Vec::new(),
            windows: Vec::new(),
            odd: Vec::new(),
        };
    };
    let mut efforts = Vec::new();
    let mut windows = Vec::new();
    let mut odd = Vec::new();
    for (id, value) in options {
        if is_effort(id) || is_window(id) {
            if let Some(value) = text(value) {
                let list = if is_effort(id) {
                    &mut efforts
                } else {
                    &mut windows
                };
                if !list.contains(&value) {
                    list.push(value);
                }
            }
            if !value.is_null() && !matches!(value, Value::String(_)) {
                odd.push(id.clone());
            }
        }
    }
    Asked {
        efforts,
        windows,
        odd,
    }
}

fn lock_id(only: &str) -> String {
    only.split_whitespace().next().unwrap_or("").to_lowercase()
}

fn flag_values<'a>(command: &'a str, flag: &str) -> Vec<String> {
    FLAG.captures_iter(command)
        .filter(|hit| hit[1].eq_ignore_ascii_case(flag))
        .map(|hit| {
            hit[2]
                .split([';', '|', '&', '(', ')', '<', '>', '`'])
                .next()
                .unwrap_or("")
                .to_owned()
        })
        .filter(|value| !value.contains('$') && !value.contains('`'))
        .collect()
}

fn hard_codes_max(command: &str) -> bool {
    flag_values(command, "context")
        .iter()
        .any(|value| max_window(&[value.to_lowercase()]).is_some_and(|(_, readable)| readable))
}

fn same_id(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Refuses a target that asks for MAX mode, a setting twice or a value that is not text.
pub fn check_target(
    target: Option<&Value>,
    what: &str,
    only: Option<&str>,
    role: &str,
) -> Result<Option<Value>, Fail> {
    let Some(target) = target else {
        return Ok(None);
    };
    let provider = target.get("providerInstanceId");
    let cursor = may_be_cursor(provider);
    let asked = options_asked(target.get("options"));
    if cursor {
        if let Some(model) = target.get("model")
            && !model.is_null()
            && !matches!(model, Value::String(_))
        {
            return Err(Fail::new(format!(
                "The {what} names its model as {}, and a model is a text id like claude-opus-5-5.",
                model
            )));
        }
        if !asked.odd.is_empty() {
            return Err(Fail::new(format!(
                "The {what} gives {} as something other than text, and an effort or a window is text like \"max\" or \"300k\".",
                asked.odd.join(" and ")
            )));
        }
        if let Some((window, readable)) = max_window(&asked.windows) {
            let fix = format!(
                "Run `100x config role {role} --model {} --option contextWindow=300k --global`.{}",
                target
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("<model>"),
                if target
                    .get("providerInstanceId")
                    .is_some_and(|_| names_cursor(provider))
                {
                    ""
                } else {
                    " If this model is not on Cursor, name its provider with `--provider <app>` and this check leaves it alone."
                }
            );
            return Err(Fail::new(if readable {
                format!(
                    "The {what} is set to a {window} context window, which is MAX mode on Cursor, and a helper never starts in MAX mode. {fix}"
                )
            } else {
                format!(
                    "The {what} sets a context window of \"{window}\", which is not a size 100x can read, so it cannot tell it from MAX mode on Cursor. {fix}"
                )
            }));
        }
        if let Some(only) = only.filter(|only| !only.is_empty()) {
            let target_model = target.get("model").and_then(Value::as_str).unwrap_or("");
            let asked_text = options_asked(target.get("options"));
            let lock = lock_id_with_selection(only);
            let exactly = |list: &[String], want: &Option<String>| match want {
                Some(want) => list.len() == 1 && &list[0] == want,
                None => list.is_empty(),
            };
            let provider_ok = provider.is_none_or(|_| names_cursor(provider));
            if text(&Value::String(target_model.to_owned())).as_deref() != Some(lock.id.as_str())
                || !exactly(&asked_text.efforts, &lock.effort)
                || !exactly(&asked_text.windows, &lock.window)
                || !provider_ok
            {
                return Err(Fail::new(format!(
                    "The {what} is {}, and helpers on this machine are locked to {} by helper.only in the global config. Run `100x config role {role} --provider cursor --model {} --global`, or the owner lifts the lock with `100x config unset helper.only --global`.",
                    target_model, lock.id, lock.id
                )));
            }
        }
    }
    Ok(Some(target.clone()))
}

struct LockSelection {
    id: String,
    effort: Option<String>,
    window: Option<String>,
}

fn lock_id_with_selection(only: &str) -> LockSelection {
    let mut id = String::new();
    let mut effort = None;
    let mut window = None;
    for (at, word) in only.split_whitespace().enumerate() {
        if at == 0 {
            id = word.to_lowercase();
            continue;
        }
        let Some((key, value)) = word.split_once('=') else {
            continue;
        };
        let value = value.trim().to_lowercase();
        if value.is_empty() {
            continue;
        }
        if is_effort(key) {
            effort = Some(value);
        } else if is_window(key) {
            window = Some(value);
        }
    }
    LockSelection { id, effort, window }
}

/// The target a role starts on, checked against `helper.only`.
pub fn helper_target(config: &Value, role: &str, what: &str) -> Result<Option<Value>, Fail> {
    config::helper_target(config, role, what)
}

/// Refuses a judge command that hard-codes MAX mode or another model under a lock.
pub fn check_command(
    command: &str,
    provider: Option<&Value>,
    what: &str,
    only: Option<&str>,
) -> Result<(), Fail> {
    if !command.is_empty() && may_be_cursor(provider) && hard_codes_max(command) {
        return Err(Fail::new(format!(
            "The {what} command passes --context 1m, which is MAX mode on Cursor, and a helper never starts in MAX mode. Run `100x config unset review.command --global` and set the SDK line from `100x ref apps`."
        )));
    }
    if let Some(only) = only.filter(|only| !only.is_empty()) {
        let lock = lock_id(only);
        if let Some(other) = flag_values(command, "model")
            .into_iter()
            .find(|model| !same_id(model, &lock))
        {
            return Err(Fail::new(format!(
                "The {what} command names the model {other} itself, and helpers on this machine are locked to {lock} by helper.only in the global config. Let it read $X100_MODEL, as `100x ref apps` shows, or run `100x config unset review.command --global`."
            )));
        }
    }
    Ok(())
}

/// Cursor guidance no longer names the Task tool. Distill starts helpers through its own subagent tool.
pub fn cursor_route(target: Option<&Value>) -> String {
    let model = target
        .and_then(|target| target.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty());
    let model = model.map_or(String::new(), |model| format!(", `model: \"{model}\"`"));
    format!(
        "Start the judge with the `spawn_subagent` tool, `subagent_type: \"x100-judge\"`, `prompt` = the task{model}, `background: true`. Distill wakes this thread when it ends, so never sleep or poll."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_command_that_hard_codes_max_mode_is_refused_and_the_readable_form_passes() {
        let provider = json!("cursor");
        let provider = Some(&provider);
        assert!(
            check_command("judge --context 1m", provider, "review", None)
                .expect_err("max")
                .message
                .contains("MAX mode")
        );
        assert!(check_command("judge --context 300k", provider, "review", None).is_ok());
    }

    #[test]
    fn a_command_under_a_lock_may_not_name_another_model() {
        let error = check_command(
            "judge --model other-model",
            Some(&json!("cursor")),
            "review",
            Some("muse-wonder-1.0 reasoning_effort=max"),
        )
        .expect_err("locked");
        assert!(error.message.contains("other-model"));
        assert!(error.message.contains("muse-wonder-1.0"));
    }

    #[test]
    fn cursor_route_names_distills_subagent_tool_and_the_target_model() {
        let route = cursor_route(Some(&json!({"model": "muse-wonder-1.0"})));
        assert!(route.contains("spawn_subagent"));
        assert!(route.contains("x100-judge"));
        assert!(route.contains("muse-wonder-1.0"));
        assert!(!route.contains("Task tool"));
    }

    #[test]
    fn a_target_that_asks_for_a_million_token_window_is_refused() {
        let target = json!({"model": "m", "providerInstanceId": "cursor", "options": {"contextWindow": "1m"}});
        let error = check_target(Some(&target), "judge", None, "review").expect_err("max");
        assert!(error.message.contains("MAX mode"));
    }

    #[test]
    fn a_target_option_that_is_not_text_is_refused() {
        let target =
            json!({"model": "m", "providerInstanceId": "cursor", "options": {"effort": 3}});
        let error = check_target(Some(&target), "judge", None, "review").expect_err("odd");
        assert!(error.message.contains("effort"));
    }
}
