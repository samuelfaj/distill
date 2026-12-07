// Modified for Distill by Samuel Fajreldines, 2026.
//! What a judge may be started on, and how a shell judge is routed (upstream `lib/delegate.mjs`).

use regex::Regex;
use serde_json::Value;

use crate::{Fail, config};
use crate::config::helper;

fn text(value: &Value) -> Option<String> {
    let raw = match value {
        Value::String(text) => text.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Null | Value::Array(_) | Value::Object(_) => return None,
    };
    let clean = helper::clean(&raw);
    (!clean.is_empty()).then_some(clean)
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
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (number, None),
    };
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.is_some_and(|fraction| {
            fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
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
    only.split_whitespace().next().unwrap_or("").to_owned()
}

/// Shell quotes, `$'...'` and `$IFS` are only spelling, so the flags they carry are still read (upstream `unquoted`).
fn unquoted(command: &str) -> String {
    command
        .replace("$'", "'")
        .replace(['"', '\'', '\\'], "")
        .replace("${IFS}", " ")
        .replace("$IFS", " ")
}

fn flag_values(command: &str, flag: &str) -> Vec<String> {
    let command = unquoted(command);
    let pattern = format!(r"(?i)--{}(?:\s|=)+([^\s]+)", regex::escape(flag));
    let flag = Regex::new(&pattern).expect("flag");
    flag.captures_iter(&command)
        .map(|hit| {
            hit[1]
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
        .any(|value| max_window(&[helper::clean(value)]).is_some_and(|(_, readable)| readable))
}

fn same_id(a: &str, b: &str) -> bool {
    text(&Value::String(a.to_owned())) == text(&Value::String(b.to_owned()))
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
                if provider.is_some_and(truthy) {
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
    }
    let only = only.filter(|only| !only.is_empty());
    // A target with no model means "the model this thread runs", which nothing can check, so under a lock it becomes the locked selection.
    if let Some(only) = only
        && !target.get("model").is_some_and(truthy)
    {
        let locked = locked_target(only);
        let mut out = target.as_object().cloned().unwrap_or_default();
        if let Some(locked) = locked.as_object() {
            for (key, value) in locked {
                out.insert(key.clone(), value.clone());
            }
        }
        let keep = target
            .get("providerInstanceId")
            .filter(|provider| truthy(provider) && is_cursor_provider(provider));
        out.insert(
            "providerInstanceId".to_owned(),
            keep.cloned()
                .unwrap_or_else(|| Value::String("cursor".to_owned())),
        );
        return Ok(Some(Value::Object(out)));
    }
    if let Some(only) = only {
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
    Ok(Some(target.clone()))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_cursor_provider(provider: &Value) -> bool {
    match provider {
        Value::Null => true,
        Value::String(name) => name.is_empty() || name.to_lowercase().contains("cursor"),
        _ => false,
    }
}

/// The selection `helper.only` locks every helper to (upstream `lockedTarget`).
fn locked_target(only: &str) -> Value {
    let lock = lock_id_with_selection(only);
    let mut options = serde_json::Map::new();
    if let Some(effort) = lock.effort {
        options.insert("reasoning_effort".to_owned(), Value::String(effort));
    }
    if let Some(window) = lock.window {
        options.insert("contextWindow".to_owned(), Value::String(window));
    }
    serde_json::json!({
        "providerInstanceId": "cursor",
        "model": lock.id,
        "options": Value::Object(options),
    })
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

/// The target a role starts on, checked against `helper.only`. A role with no model is `None`:
/// only a review judge becomes the locked selection in that case, as upstream does for a null target.
pub fn helper_target(config: &Value, role: &str, what: &str) -> Result<Option<Value>, Fail> {
    let only = config.get("helper").and_then(|helper| helper.get("only"));
    let locked = only.is_some_and(truthy);
    if config::target_for(config, role).is_null() && !(locked && role == "review") {
        return Ok(None);
    }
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
    fn shell_quoting_and_ifs_do_not_hide_a_max_mode_flag_or_a_locked_model() {
        let provider = json!("cursor");
        let provider = Some(&provider);
        for command in [
            "agent --context \"1m\"",
            "agent --context '1m'",
            "agent --context${IFS}1m",
            "agent --context $'1m'",
            "agent --context=1m;",
        ] {
            assert!(
                check_command(command, provider, "review", None)
                    .expect_err(command)
                    .message
                    .contains("MAX mode"),
                "{command}"
            );
        }
        check_command(
            "judge --model \"muse-wonder-1.0\"",
            provider,
            "review",
            Some("muse-wonder-1.0 reasoning_effort=max"),
        )
        .expect("the quoted model is the locked one");
    }

    #[test]
    fn an_empty_model_flag_does_not_hide_a_later_context_flag() {
        let provider = json!("cursor");
        let provider = Some(&provider);
        assert!(
            check_command(
                "agent --model \"\" --context 1m",
                provider,
                "review",
                None
            )
            .expect_err("max")
            .message
            .contains("MAX mode")
        );
    }

    #[test]
    fn compatibility_forms_and_invisible_characters_do_not_hide_a_max_window_or_a_locked_model() {
        let provider = json!("cursor");
        let provider = Some(&provider);
        for command in ["judge --context 1ｍ", "judge --context 1\u{200B}m"] {
            assert!(
                check_command(command, provider, "review", None)
                    .expect_err(command)
                    .message
                    .contains("MAX mode"),
                "{command}"
            );
        }
        check_command(
            "judge --model \"Ｍuse-Wonder-1.0\"",
            provider,
            "review",
            Some("muse-wonder-1.0 reasoning_effort=max"),
        )
        .expect("the compatibility form is the locked model");
    }

    #[test]
    fn a_window_that_is_not_a_size_is_not_max_mode_for_a_command_and_is_unreadable_for_a_target() {
        let provider = json!("cursor");
        let provider = Some(&provider);
        for command in [
            "judge --context 1e6",
            "judge --context inf",
            "judge --context .5m",
        ] {
            check_command(command, provider, "review", None).expect(command);
        }
        let target = json!({
            "model": "m",
            "providerInstanceId": "cursor",
            "options": {"contextWindow": "1e6"}
        });
        let error = check_target(Some(&target), "judge", None, "review").expect_err("unreadable");
        assert!(error.message.contains("not a size 100x can read"));
    }

    #[test]
    fn a_target_with_no_model_becomes_the_locked_selection() {
        let target = json!({"options": {"effort": "max"}});
        let locked = check_target(
            Some(&target),
            "judge",
            Some("muse-wonder-1.0 contextWindow=300k"),
            "review",
        )
        .expect("locked")
        .expect("target");
        assert_eq!(locked["model"], "muse-wonder-1.0");
        assert_eq!(locked["providerInstanceId"], "cursor");
        assert_eq!(locked["options"]["contextWindow"], "300k");
        assert!(locked["options"].get("reasoning_effort").is_none());
        assert!(locked["options"].get("effort").is_none());
    }

    #[test]
    fn a_role_with_no_model_is_none_except_a_review_judge_that_becomes_the_locked_selection() {
        let config = json!({
            "review": {"model": null, "fallbackModel": null},
            "helper": {"only": null}
        });
        assert_eq!(
            helper_target(&config, "fallback", "fallback judge").expect("fallback"),
            None
        );
        let locked = json!({
            "review": {"model": null, "fallbackModel": null},
            "helper": {"only": "muse-wonder-1.0 reasoning_effort=max"}
        });
        assert_eq!(
            helper_target(&locked, "fallback", "fallback judge").expect("fallback"),
            None
        );
        assert_eq!(
            helper_target(&locked, "review", "judge").expect("judge"),
            Some(json!({
                "providerInstanceId": "cursor",
                "model": "muse-wonder-1.0",
                "options": {"reasoning_effort": "max"}
            }))
        );
    }

    #[test]
    fn a_non_string_lock_is_refused_for_a_review_judge_with_no_model() {
        let config = json!({"review": {"model": null}, "helper": {"only": 5}});
        let error = helper_target(&config, "review", "judge").expect_err("refused");
        assert!(
            error.message.contains("helper.only must be a string like"),
            "{}",
            error.message
        );
        let other = json!({
            "review": {"model": null},
            "fallback": {"model": null},
            "helper": {"only": 5}
        });
        assert_eq!(
            helper_target(&other, "fallback", "fallback judge").expect("fallback"),
            None
        );
    }

    #[test]
    fn the_lock_is_named_in_the_message_as_it_was_written() {
        let error = check_command(
            "judge --model other-model",
            Some(&json!("cursor")),
            "review",
            Some("Muse-Wonder-1.0 reasoning_effort=max"),
        )
        .expect_err("locked");
        assert!(error.message.contains("locked to Muse-Wonder-1.0"));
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
    fn any_named_provider_keeps_the_cursor_hint_out() {
        let target = json!({
            "model": "m",
            "providerInstanceId": "my provider",
            "options": {"contextWindow": "1m"}
        });
        let error = check_target(Some(&target), "judge", None, "review").expect_err("max");
        assert!(error.message.contains("MAX mode"));
        assert!(!error.message.contains("If this model is not on Cursor"));
    }

    #[test]
    fn a_target_option_that_is_not_text_is_refused() {
        let target =
            json!({"model": "m", "providerInstanceId": "cursor", "options": {"effort": 3}});
        let error = check_target(Some(&target), "judge", None, "review").expect_err("odd");
        assert!(error.message.contains("effort"));
    }
}
