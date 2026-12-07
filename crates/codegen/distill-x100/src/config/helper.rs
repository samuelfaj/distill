// Modified for Distill by Samuel Fajreldines, 2026.
//! The part of `helper.only` and `checkTarget` the settings command needs
//! (upstream `lib/helper-lock.mjs` and `checkTarget` in `lib/delegate.mjs`).

use serde_json::{Map, Value, json};

use crate::Fail;

use super::target_for;

const EXAMPLE: &str = "\"claude-opus-5-5 reasoning_effort=max context=300k\"";
const EFFORT: [&str; 2] = ["reasoningeffort", "effort"];
const WINDOW: [&str; 2] = ["context", "contextwindow"];

fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

// The compatibility forms Node folds with NFKC, at least the ones settings use.
fn nfkc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        let code = c as u32;
        if (0xFF01..=0xFF5E).contains(&code) {
            out.push(char::from_u32(code - 0xFEE0).unwrap_or(c));
            continue;
        }
        match c {
            '\u{3000}' => out.push(' '),
            'ﬀ' => out.push_str("ff"),
            'ﬁ' => out.push_str("fi"),
            'ﬂ' => out.push_str("fl"),
            'ﬃ' => out.push_str("ffi"),
            'ﬄ' => out.push_str("ffl"),
            'ﬅ' | 'ﬆ' => out.push_str("st"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn clean(value: &str) -> String {
    let folded = nfkc(value).to_lowercase();
    let mut out = String::with_capacity(folded.len());
    for c in folded.chars() {
        if c.is_whitespace() || is_format(c) {
            continue;
        }
        out.push(c);
    }
    out
}

fn fold(id: &str) -> String {
    nfkc(id)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => None,
        Value::String(value) => {
            let clean = clean(value);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(clean(&value.to_string())),
    }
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

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn names_cursor(provider: &str) -> bool {
    provider.to_lowercase().contains("cursor")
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
    !plain || names_cursor(name)
}

fn is_cursor_provider(provider: Option<&Value>) -> bool {
    match provider {
        None | Some(Value::Null) => true,
        Some(Value::String(name)) => name.is_empty() || names_cursor(name),
        Some(_) => false,
    }
}

fn parse_size(window: &str) -> Option<f64> {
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
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(fraction) = fraction
        && (fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    number.parse::<f64>().ok().map(|size| size * scale)
}

fn max_window(windows: &[String]) -> Option<(String, bool)> {
    for window in windows {
        match parse_size(window) {
            None => return Some((window.clone(), false)),
            Some(size) if size >= 1e6 => return Some((window.clone(), true)),
            Some(_) => {}
        }
    }
    None
}

struct Pair {
    id: String,
    value: Value,
}

struct Selection {
    efforts: Vec<String>,
    windows: Vec<String>,
    odd: Vec<String>,
    effort: Option<String>,
    window: Option<String>,
    effort_ids: Vec<String>,
    window_ids: Vec<String>,
}

fn selection(pairs: &[Pair]) -> Selection {
    let gather = |names: &[&str]| {
        let mut out: Vec<String> = Vec::new();
        for pair in pairs {
            if !names.contains(&fold(&pair.id).as_str()) {
                continue;
            }
            if let Some(value) = text(&pair.value)
                && !out.contains(&value)
            {
                out.push(value);
            }
        }
        out
    };
    let ids_of = |names: &[&str]| {
        pairs
            .iter()
            .filter(|pair| names.contains(&fold(&pair.id).as_str()) && text(&pair.value).is_some())
            .map(|pair| pair.id.clone())
            .collect::<Vec<_>>()
    };
    let odd = pairs
        .iter()
        .filter(|pair| {
            [EFFORT.as_slice(), WINDOW.as_slice()]
                .concat()
                .contains(&fold(&pair.id).as_str())
                && !matches!(pair.value, Value::Null | Value::String(_))
        })
        .map(|pair| pair.id.clone())
        .collect();
    let efforts = gather(&EFFORT);
    let windows = gather(&WINDOW);
    Selection {
        effort: efforts.first().cloned(),
        effort_ids: ids_of(&EFFORT),
        window_ids: ids_of(&WINDOW),
        window: windows.first().cloned(),
        odd,
        efforts,
        windows,
    }
}

fn parse_only(only: &str) -> Result<(), String> {
    let trimmed = only.trim();
    let mut words = trimmed.split_whitespace();
    let id = words.next().unwrap_or("");
    if id.is_empty() {
        return Err(format!(
            "helper.only is empty. It must look like {EXAMPLE}. `100x config unset helper.only --global` removes the lock."
        ));
    }
    let shape = || {
        format!(
            "helper.only must look like \"<model id> <parameter>=<value> ...\", for example {EXAMPLE}. It is \"{only}\"."
        )
    };
    if id.contains('=') {
        return Err(shape());
    }
    let rest: Vec<&str> = words.collect();
    let mut params = Vec::new();
    for item in rest {
        let Some((name, value)) = item.split_once('=') else {
            return Err(shape());
        };
        if name.is_empty() {
            return Err(shape());
        }
        if value.is_empty() {
            return Err(format!(
                "helper.only gives {name} no value. It is \"{only}\"."
            ));
        }
        params.push(Pair {
            id: name.to_owned(),
            value: Value::String(value.to_owned()),
        });
    }
    let kinds: Vec<String> = params
        .iter()
        .map(|pair| {
            let folded = fold(&pair.id);
            if EFFORT.contains(&folded.as_str()) {
                "effort".to_owned()
            } else if WINDOW.contains(&folded.as_str()) {
                "context window".to_owned()
            } else {
                folded
            }
        })
        .collect();
    for (at, kind) in kinds.iter().enumerate() {
        if kinds[..at].contains(kind) {
            return Err(format!(
                "helper.only names the {kind} twice, so it names no one selection. It is \"{only}\"."
            ));
        }
    }
    let asked = selection(&params);
    if let Some((window, readable)) = max_window(&asked.windows) {
        let reason = if readable {
            "MAX mode on Cursor, and a helper never starts in MAX mode"
        } else {
            "not a size 100x can read"
        };
        return Err(format!(
            "helper.only names a {window} context window, which is {reason}. Use context=300k."
        ));
    }
    Ok(())
}

fn lock_selection(only: &str) -> Result<(String, Selection), Fail> {
    parse_only(only).map_err(Fail::new)?;
    let mut words = only.split_whitespace();
    let id = words.next().unwrap_or("").to_owned();
    let pairs: Vec<Pair> = words
        .map(|item| {
            let (name, value) = item.split_once('=').unwrap_or((item, ""));
            Pair {
                id: name.to_owned(),
                value: Value::String(value.to_owned()),
            }
        })
        .collect();
    Ok((id, selection(&pairs)))
}

fn locked_target(only: &str) -> Result<Value, Fail> {
    let (id, _) = lock_selection(only)?;
    let mut words = only.split_whitespace();
    let id = words.next().unwrap_or(id.as_str()).to_owned();
    let pairs: Vec<Pair> = words
        .map(|item| {
            let (name, value) = item.split_once('=').unwrap_or((item, ""));
            Pair {
                id: name.to_owned(),
                value: Value::String(value.to_owned()),
            }
        })
        .collect();
    let raw = |names: &[&str]| {
        pairs
            .iter()
            .find(|pair| names.contains(&fold(&pair.id).as_str()))
            .map(|pair| pair.value.clone())
    };
    let mut options = Map::new();
    if let Some(value) = raw(&EFFORT) {
        options.insert("reasoning_effort".to_owned(), value);
    }
    if let Some(value) = raw(&WINDOW) {
        options.insert("contextWindow".to_owned(), value);
    }
    Ok(json!({
        "providerInstanceId": "cursor",
        "model": id,
        "options": Value::Object(options),
    }))
}

fn locked_command(role: &str, only: &str) -> Result<String, Fail> {
    let target = locked_target(only)?;
    let model = target.get("model").cloned().unwrap_or(Value::Null);
    let options = target.get("options").and_then(Value::as_object);
    let flags = options
        .into_iter()
        .flat_map(|options| options.iter())
        .map(|(id, value)| format!("--option {id}={}", value.as_str().unwrap_or_default()))
        .collect::<Vec<_>>();
    let suffix = if flags.is_empty() {
        String::new()
    } else {
        format!(" {}", flags.join(" "))
    };
    Ok(format!(
        "100x config role {role} --provider cursor --model {}{suffix} --global",
        model.as_str().unwrap_or_default()
    ))
}

fn words(id: &str, efforts: &[String], windows: &[String]) -> String {
    let parts = [
        (!efforts.is_empty()).then(|| format!("effort {}", efforts.join(" and "))),
        (!windows.is_empty()).then(|| format!("window {}", windows.join(" and "))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if parts.is_empty() {
        id.to_owned()
    } else {
        format!("{id} ({})", parts.join(", "))
    }
}

fn outside_lock(target: &Value, only: &str) -> Result<Option<String>, Fail> {
    if only.is_empty() {
        return Ok(None);
    }
    let Some(model) = target.get("model").filter(|model| truthy(model)) else {
        return Ok(None);
    };
    let (lock_id, lock) = lock_selection(only)?;
    let asked = match target.get("options") {
        Some(Value::Object(options)) => {
            let pairs: Vec<Pair> = options
                .iter()
                .map(|(id, value)| Pair {
                    id: id.clone(),
                    value: value.clone(),
                })
                .collect();
            selection(&pairs)
        }
        _ => selection(&[]),
    };
    let exactly = |list: &[String], want: &Option<String>| match want {
        Some(want) => list.len() == 1 && &list[0] == want,
        None => list.is_empty(),
    };
    let provider_ok = is_cursor_provider(target.get("providerInstanceId"));
    if text(&Value::String(lock_id.clone())) == text(model)
        && exactly(&asked.efforts, &lock.effort)
        && exactly(&asked.windows, &lock.window)
        && provider_ok
    {
        return Ok(None);
    }
    let provider = if provider_ok {
        String::new()
    } else {
        format!(
            " on the provider {}",
            compact(target.get("providerInstanceId").unwrap_or(&Value::Null))
        )
    };
    Ok(Some(format!(
        "is {}{provider}, and helpers on this machine are locked to {} by helper.only in the global config",
        words(
            model.as_str().unwrap_or_default(),
            &asked.efforts,
            &asked.windows
        ),
        words(&lock_id, &lock.efforts, &lock.windows)
    )))
}

fn check_target(
    target: Option<&Value>,
    what: &str,
    only: Option<&str>,
    role: &str,
) -> Result<Option<Value>, Fail> {
    let Some(target) = target else {
        return Ok(None);
    };
    let cursor = may_be_cursor(target.get("providerInstanceId"));
    let asked = match target.get("options") {
        Some(Value::Object(options)) => {
            let pairs: Vec<Pair> = options
                .iter()
                .map(|(id, value)| Pair {
                    id: id.clone(),
                    value: value.clone(),
                })
                .collect();
            selection(&pairs)
        }
        _ => selection(&[]),
    };
    if cursor {
        if let Some(model) = target.get("model")
            && !matches!(model, Value::Null | Value::String(_))
        {
            return Err(Fail::new(format!(
                "The {what} names its model as {}, and a model is a text id like claude-opus-5-5.",
                compact(model)
            )));
        }
        if !asked.odd.is_empty() {
            return Err(Fail::new(format!(
                "The {what} gives {} as something other than text, and an effort or a window is text like \"max\" or \"300k\".",
                asked.odd.join(" and ")
            )));
        }
        if let Some((window, readable)) = max_window(&asked.windows) {
            let model = target
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("<model>");
            let provider = target.get("providerInstanceId").is_some_and(truthy);
            let fix = format!(
                "Run `100x config role {role} --model {model} --option contextWindow=300k --global`.{}",
                if provider {
                    String::new()
                } else {
                    " If this model is not on Cursor, name its provider with `--provider <app>` and this check leaves it alone.".to_owned()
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
    if let Some(only) = only.filter(|only| !only.is_empty())
        && !target.get("model").is_some_and(truthy)
    {
        let locked = locked_target(only)?;
        let mut out = target.as_object().cloned().unwrap_or_default();
        if let Some(locked) = locked.as_object() {
            for (key, value) in locked {
                out.insert(key.clone(), value.clone());
            }
        }
        let provider = match target.get("providerInstanceId") {
            Some(value) if truthy(value) && is_cursor_provider(Some(value)) => value.clone(),
            _ => Value::String("cursor".to_owned()),
        };
        out.insert("providerInstanceId".to_owned(), provider);
        return Ok(Some(Value::Object(out)));
    }
    if cursor {
        let twice = if asked.efforts.len() > 1 {
            Some(("effort", &asked.efforts, &asked.effort_ids))
        } else if asked.windows.len() > 1 {
            Some(("context window", &asked.windows, &asked.window_ids))
        } else {
            None
        };
        if let Some((kind, values, ids)) = twice {
            let path = match role {
                "review" => "review.options",
                "fallback" => "review.fallbackOptions",
                "overnight" => "overnight.options",
                _ => "<role>.options",
            };
            let unsets = ids
                .iter()
                .map(|id| format!("`100x config unset {path}.{id}`"))
                .collect::<Vec<_>>()
                .join(" or ");
            return Err(Fail::new(format!(
                "The {what} sets its {kind} twice, to {}, so it asks for no one selection. Keep one of {} and remove the others with {unsets}, adding --global or --local for the file that holds it.",
                values.join(" and "),
                ids.join(", ")
            )));
        }
    }
    if let Some(only) = only.filter(|only| !only.is_empty())
        && let Some(outside) = outside_lock(target, only)?
    {
        return Err(Fail::new(format!(
            "The {what} {outside}. `{}` sets it, or the owner lifts the lock with `100x config unset helper.only --global`.",
            locked_command(role, only)?
        )));
    }
    Ok(Some(target.clone()))
}

pub(crate) fn helper_target(config: &Value, role: &str, what: &str) -> Result<Option<Value>, Fail> {
    let raw = config.get("helper").and_then(|helper| helper.get("only"));
    let mut target = target_for(config, role);
    let only = match raw {
        Some(Value::String(value)) if !value.is_empty() => Some(value.as_str()),
        Some(value) if truthy(value) => {
            if target.is_null() && role != "review" {
                return Ok(None);
            }
            return Err(Fail::new(format!(
                "helper.only must be a string like {EXAMPLE}. It is {}.",
                compact(value)
            )));
        }
        _ => None,
    };
    if target.is_null() {
        if only.is_some() && role == "review" {
            target = json!({});
        } else {
            return Ok(None);
        }
    }
    check_target(Some(&target), what, only, role)
}

pub(super) fn validate_only(only: &str) -> Result<(), String> {
    parse_only(only)
}
