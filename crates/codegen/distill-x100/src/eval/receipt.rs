// Modified for Distill by Samuel Fajreldines, 2026.
//! What a helper run left behind, kept as a sealed file (upstream
//! `lib/receipt.mjs`). Distill writes receipts at `<global>/receipts/<agent
//! id>.json` when a subagent finishes; `100x eval bakeoff mark --receipt`
//! reads them.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::Fail;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A run in MAX mode, or at a 1m window, which is MAX mode on this account
/// whether or not the result carries the flag.
pub fn ran_in_max(receipt: &Value) -> bool {
    if receipt
        .get("ran")
        .and_then(|ran| ran.get("maxMode"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let params = receipt
        .get("ran")
        .and_then(|ran| ran.get("params"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let asked = pairs_selection(&params);
    max_window(&asked.windows).is_some() || !asked.odd.is_empty()
}

fn fold(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let clean = clean(text);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(clean(&value.to_string())),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

struct Selection {
    windows: Vec<String>,
    odd: Vec<String>,
}

fn pairs_selection(params: &[Value]) -> Selection {
    let mut windows = Vec::new();
    let mut odd = Vec::new();
    for param in params {
        let id = param.get("id").and_then(Value::as_str).unwrap_or("");
        let folded = fold(id);
        if !matches!(folded.as_str(), "context" | "contextwindow") {
            continue;
        }
        if let Some(value) = param.get("value").and_then(text_of)
            && !windows.contains(&value)
        {
            windows.push(value);
        }
        if !param.get("value").is_none_or(Value::is_null)
            && !matches!(param.get("value"), Some(Value::String(_)))
        {
            odd.push(id.to_owned());
        }
    }
    Selection { windows, odd }
}

fn window_size(window: &str) -> Option<f64> {
    let (number, scale) = if let Some(number) = window.strip_suffix('k') {
        (number, 1e3)
    } else if let Some(number) = window.strip_suffix('m') {
        (number, 1e6)
    } else {
        (window, 1.0)
    };
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (number, None),
    };
    if whole.is_empty()
        || !whole.chars().all(|digit| digit.is_ascii_digit())
        || fraction.is_some_and(|fraction| {
            fraction.is_empty() || !fraction.chars().all(|digit| digit.is_ascii_digit())
        })
    {
        return None;
    }
    number.parse::<f64>().ok().map(|size| size * scale)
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

/// A receipt this tool wrote has a list of `{ id, value }` for the settings
/// that ran, or none.
fn params_listed(receipt: &Value) -> bool {
    match receipt.get("ran").and_then(|ran| ran.get("params")) {
        None => true,
        Some(Value::Array(params)) => params
            .iter()
            .all(|param| param.get("id").is_some_and(Value::is_string)),
        Some(_) => false,
    }
}

/// In one fixed order, so the same settings read the same wherever they are
/// printed or compared.
pub fn receipt_params(receipt: &Value) -> BTreeMap<String, Value> {
    let mut params = BTreeMap::new();
    if let Some(list) = receipt
        .get("ran")
        .and_then(|ran| ran.get("params"))
        .and_then(Value::as_array)
    {
        for param in list {
            if let Some(id) = param.get("id").and_then(Value::as_str) {
                params.insert(
                    id.to_owned(),
                    param.get("value").cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
    params
}

/// The receipt as the tool can vouch for it, or a refusal that says why.
/// `sha` identifies this exact file.
pub fn read_receipt(global: &Path, file: &Path) -> Result<(Value, String), Fail> {
    if !file.exists() {
        return Err(Fail::new(format!(
            "There is no receipt at {}. Start the helper with the spawn_subagent tool, and when it finishes copy {}/receipts/<agent id>.json and its .seal to that path and to that path with .seal on the end.",
            file.display(),
            global.display()
        )));
    }
    if crate::seal::seal_state(global, file) != crate::seal::SealState::Ok {
        return Err(Fail::new(format!(
            "{} is not a receipt this machine's 100x wrote, or it was edited since. A receipt is the copy of {}/receipts/<agent id>.json and the .seal beside it that Distill wrote and signed with the 100x key in the global folder when the helper finished.",
            file.display(),
            global.display()
        )));
    }
    let text = fs::read_to_string(file)?;
    let receipt: Value = serde_json::from_str(&text)
        .map_err(|error| Fail::new(format!("{} is not valid JSON: {error}", file.display())))?;
    let bad = |why: &str| Fail::new(format!("{} is not a receipt: {why}.", file.display()));
    if receipt.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(bad("its version is not 1"));
    }
    if !receipt
        .get("requested")
        .and_then(|value| value.get("id"))
        .is_some_and(Value::is_string)
    {
        return Err(bad("it names no model that was asked for"));
    }
    if !receipt
        .get("ran")
        .and_then(|value| value.get("id"))
        .is_some_and(Value::is_string)
    {
        return Err(bad(
            "the SDK reported no model that ran, so the model of this run is not known",
        ));
    }
    if !params_listed(&receipt) {
        return Err(bad(
            "the settings that ran are not a list of id and value, so the settings of this run are not known",
        ));
    }
    if ran_in_max(&receipt) {
        return Err(bad(
            "the SDK reported MAX mode or a 1m window for this run, and a helper never runs in MAX mode, so it cannot back a record",
        ));
    }
    if !receipt.get("runId").is_some_and(Value::is_string)
        || !receipt.get("agentId").is_some_and(Value::is_string)
    {
        return Err(bad("it names no run"));
    }
    let sha = sha256_hex(text.as_bytes());
    Ok((receipt, sha))
}

/// What a saved receipt does for its record: `backed`, `other-machine` or
/// `typed`.
pub fn receipt_state(global: &Path, file: &Path, sha: &str) -> &'static str {
    if sha.is_empty() || !file.exists() {
        return "typed";
    }
    let Ok(bytes) = fs::read(file) else {
        return "typed";
    };
    if sha256_hex(&bytes) != sha {
        return "typed";
    }
    let Ok(receipt) = serde_json::from_slice::<Value>(&bytes) else {
        return "typed";
    };
    if ran_in_max(&receipt) || !params_listed(&receipt) {
        return "typed";
    }
    if crate::seal::seal_state(global, file) == crate::seal::SealState::Ok {
        return "backed";
    }
    if crate::seal::seal_has_shape(file) {
        "other-machine"
    } else {
        "typed"
    }
}

pub fn receipt_backs(global: &Path, file: &Path, sha: &str) -> bool {
    receipt_state(global, file, sha) == "backed"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt() -> Value {
        serde_json::json!({
            "version": 1,
            "requested": { "id": "asked", "params": [] },
            "ran": { "id": "ran", "params": [{"id": "reasoning_effort", "value": "high"}] },
            "runId": "r1",
            "agentId": "a1"
        })
    }

    #[test]
    fn only_a_plain_number_with_an_optional_lowercase_scale_is_a_window() {
        for (text, size) in [
            ("1m", Some(1e6)),
            ("300k", Some(3e5)),
            ("1.5m", Some(1.5e6)),
            ("999", Some(999.0)),
        ] {
            assert_eq!(window_size(text), size, "{text}");
        }
        for text in ["nan", "1e5", "-1", ".5", "1.", "1M", "1K", " 1m", "1_0"] {
            assert_eq!(window_size(text), None, "{text}");
        }
    }

    #[test]
    fn a_million_token_window_is_max_mode_and_a_listed_pair_is_not() {
        assert!(!ran_in_max(&receipt()));
        let mut max = receipt();
        max["ran"]["params"] = serde_json::json!([{"id": "context", "value": "1m"}]);
        assert!(ran_in_max(&max));
        let mut odd = receipt();
        odd["ran"]["params"] = serde_json::json!([{"id": "context", "value": 3}]);
        assert!(ran_in_max(&odd));
    }

    #[test]
    fn a_sealed_receipt_is_backed_and_an_edited_one_is_typed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let file = temp.path().join("receipts/a1.json");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        crate::jsonfile::write(&file, &receipt()).expect("write");
        crate::seal::seal_file(&global, &file).expect("seal");
        let (_, sha) = read_receipt(&global, &file).expect("read");
        assert_eq!(receipt_state(&global, &file, &sha), "backed");
        std::fs::write(&file, "{}").expect("edit");
        assert_eq!(receipt_state(&global, &file, &sha), "typed");
    }
}
