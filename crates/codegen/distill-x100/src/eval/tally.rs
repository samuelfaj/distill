// Modified for Distill by Samuel Fajreldines, 2026.
//! The counts, the verdict and the report of a bake-off (upstream
//! `lib/eval/tally.mjs`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::Fail;
use crate::review::models::same_model;

use super::blind::{
    ORDERS, Pattern, arm_folder, label_patterns, leak_patterns, load_config, path_words, paths,
    pinned_mismatch, read_json, scan_for_leaks,
};
use super::receipt::{receipt_state, sha256_hex};
use super::stats::{median, sign_test, wilson};
use super::words::{are, duration, plural, shell_path, to_fixed};

/// "Ahead" needs at least 6 decisive pairs and an exact two-sided sign test
/// under 0.05.
pub const MIN_DECISIVE: u64 = 6;
pub const ALPHA: f64 = 0.05;

const JUDGE_ONLY: [(&str, &str); 2] = [
    ("key.json", r"(?i)(?-u:\b)key\.(?:json|sha256)(?-u:\b)"),
    ("the tasks folder", r"(?-u:\b)tasks/"),
];

/// The first `count` UTF-16 units, which is what `String.slice(0, count)` keeps.
fn first_units(text: &str, count: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(count).collect::<Vec<_>>())
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Number(number) => number.to_string(),
        Value::Bool(value) => value.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn string(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}

fn array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// Distinct values in first-seen order, as `new Set` keeps them.
fn first_seen(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn is_foreign_quote(sealed: Option<&str>, quoted: &str) -> bool {
    sealed.is_some_and(|sealed| !sealed.is_empty() && sealed != quoted)
}

fn side_for(order: &str, winner: &str) -> String {
    if winner == "tie" {
        return "tie".to_owned();
    }
    if (winner == "A") == (order == ORDERS[0]) {
        "first".to_owned()
    } else {
        "second".to_owned()
    }
}

struct Verdict {
    missing: bool,
    invalid: Option<String>,
    winner: String,
    why: String,
    sealed: Option<String>,
    mtime_ms: Option<f64>,
}

fn file_millis(file: &Path) -> Option<f64> {
    fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs_f64() * 1000.0)
}

fn read_verdict(dir: &Path, id: &str, order: &str) -> Verdict {
    let file = paths(dir)
        .judge
        .join(format!("{id}-{order}"))
        .join("verdict.json");
    if !file.exists() {
        return Verdict {
            missing: true,
            invalid: None,
            winner: String::new(),
            why: String::new(),
            sealed: None,
            mtime_ms: None,
        };
    }
    let parsed = fs::read_to_string(&file)
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|error| error.to_string()));
    match parsed {
        Ok(verdict) => {
            let winner = verdict.get("winner").map(text).unwrap_or_default();
            if !matches!(winner.as_str(), "A" | "B" | "tie") {
                return Verdict {
                    missing: true,
                    invalid: Some(format!(
                        "winner is {}, it must be \"A\", \"B\" or \"tie\"",
                        verdict.get("winner").map_or_else(
                            || "undefined".to_owned(),
                            |value| serde_json::to_string(value).unwrap_or_default()
                        )
                    )),
                    winner: String::new(),
                    why: String::new(),
                    sealed: None,
                    mtime_ms: None,
                };
            }
            Verdict {
                missing: false,
                invalid: None,
                winner,
                why: verdict
                    .get("why")
                    .map(text)
                    .filter(|_| verdict.get("why").is_some())
                    .unwrap_or_default(),
                sealed: verdict
                    .get("sealed")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                mtime_ms: file_millis(&file),
            }
        }
        Err(error) => Verdict {
            missing: true,
            invalid: Some(error),
            winner: String::new(),
            why: String::new(),
            sealed: None,
            mtime_ms: None,
        },
    }
}

struct Decided {
    outcome: &'static str,
    winner: Option<String>,
    sides: [String; 2],
}

fn decide(item: &Value, first: &Verdict, second: &Verdict) -> Decided {
    let sides = [
        side_for(ORDERS[0], &first.winner),
        side_for(ORDERS[1], &second.winner),
    ];
    if sides[0] != "tie" && sides[0] == sides[1] {
        let winner = item.get(sides[0].as_str()).cloned().unwrap_or(Value::Null);
        return Decided {
            outcome: "win",
            winner: Some(text(&winner)),
            sides,
        };
    }
    if !sides.contains(&"tie".to_owned()) {
        return Decided {
            outcome: "flip",
            winner: None,
            sides,
        };
    }
    Decided {
        outcome: "tie",
        winner: None,
        sides,
    }
}

fn control_labels(kind: &str) -> Vec<&'static str> {
    match kind {
        "planted" => vec!["intact", "blurred"],
        "identical" => vec!["copy-1", "copy-2"],
        _ => Vec::new(),
    }
}

fn parse_key(text: &str) -> Result<Value, Fail> {
    let key: Value = serde_json::from_str(text)
        .map_err(|error| Fail::new(format!("key.json is not valid JSON: {error}")))?;
    let bad = |why: String| {
        Fail::new(format!(
            "key.json is not a key this tool wrote: {why}. No score is printed."
        ))
    };
    if key.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(bad("its version is not 1".to_owned()));
    }
    let arms = array(key.get("arms"));
    if arms.len() != 2
        || arms
            .iter()
            .any(|arm| arm.as_str().is_none_or(str::is_empty))
        || arms[0] == arms[1]
    {
        return Err(bad("arms must be two different names".to_owned()));
    }
    let items = array(key.get("items"));
    if items.is_empty() {
        return Err(bad("items must be a list of pairs".to_owned()));
    }
    let pair_id = Regex::new(r"^pair-\d{2,}$").expect("pair id");
    let mut seen = BTreeSet::new();
    for item in items {
        let id = string(item.get("id"));
        if !pair_id.is_match(&id) {
            return Err(bad("a pair has no id like pair-01".to_owned()));
        }
        if !seen.insert(id.clone()) {
            return Err(bad(format!("{id} is listed twice")));
        }
        let kind = string(item.get("kind"));
        if kind != "real" && !matches!(kind.as_str(), "planted" | "identical") {
            let shown = match item.get("kind") {
                Some(value) => serde_json::to_string(value).unwrap_or_default(),
                None => "undefined".to_owned(),
            };
            return Err(bad(format!(
                "{id} has kind {shown}, which is not real, planted or identical"
            )));
        }
        if !item.get("brief").is_some_and(Value::is_string) {
            return Err(bad(format!("{id} has no brief")));
        }
        let labels: Vec<&str> = if kind == "real" {
            arms.iter().filter_map(Value::as_str).collect()
        } else {
            control_labels(&kind)
        };
        let first = string(item.get("first"));
        let second = string(item.get("second"));
        if first == second
            || !labels.contains(&first.as_str())
            || !labels.contains(&second.as_str())
        {
            return Err(bad(format!(
                "{id} must put {} in its first and second place",
                labels.join(" and ")
            )));
        }
    }
    Ok(key)
}

pub struct CheckedKey {
    pub key: Value,
    pub hash: String,
    pub signed: bool,
}

fn seal_token(line: &str) -> String {
    line.split_whitespace().next().unwrap_or("").to_owned()
}

pub fn check_key(dir: &Path, global: &Path) -> Result<CheckedKey, Fail> {
    let where_ = paths(dir);
    let text = fs::read_to_string(&where_.key)?;
    let mut sealed: Option<String> = None;
    let mut signature = String::new();
    if where_.seal.exists() {
        let body = fs::read_to_string(&where_.seal)?;
        let tokens: Vec<String> = body.lines().map(seal_token).collect();
        sealed = tokens.first().filter(|token| !token.is_empty()).cloned();
        signature = tokens.get(1).cloned().unwrap_or_default();
    }
    let actual = sha256_hex(text.as_bytes());
    if sealed.as_deref() != Some(actual.as_str()) {
        return Err(Fail::new(format!(
            "The key changed after it was sealed. key.sha256 says {} and key.json hashes to {actual}. No score is printed, because the arms behind A and B can no longer be trusted.",
            sealed.as_deref().unwrap_or("nothing")
        )));
    }
    let secret = crate::seal::signing_key(global, false)?;
    let signed = secret.is_some_and(|secret| {
        regex::Regex::new(r"^[0-9a-f]{64}$")
            .expect("signature")
            .is_match(&signature)
            && crate::seal::sign(actual.as_bytes(), &secret) == signature
    });
    Ok(CheckedKey {
        key: parse_key(&text)?,
        hash: actual,
        signed,
    })
}

fn config_of(m: &Value) -> String {
    let ran = string(m.get("ran")).trim().to_owned();
    let mut params = Vec::new();
    if let Some(map) = object(m.get("params")) {
        for (id, value) in map {
            params.push(format!("{id} {}", text(value)));
        }
    }
    params.sort();
    let mut parts = vec![ran];
    parts.extend(params);
    parts.join(", ")
}

fn run_minutes(runs: &Value, config: &Value, arm: &str) -> Vec<f64> {
    array(config.get("briefs"))
        .iter()
        .filter_map(|brief| {
            let id = string(brief.get("id"));
            let key = format!("{id}/{arm}");
            number(runs.get(&key).and_then(|run| run.get("minutes")))
        })
        .collect()
}

fn set_aside(
    labelled: &[(String, String)],
    total: usize,
    pairs: &[Value],
    arms: &[String],
) -> Value {
    let briefs: Vec<String> = first_seen(labelled.iter().map(|(brief, _)| brief.clone()));
    let rest: Vec<&Value> = pairs
        .iter()
        .filter(|pair| !briefs.contains(&string(pair.get("brief"))))
        .collect();
    let mut wins = Map::new();
    for arm in arms {
        wins.insert(
            arm.clone(),
            json!(
                rest.iter()
                    .filter(|pair| string(pair.get("winner")) == *arm)
                    .count()
            ),
        );
    }
    let decisive = count(&wins[&arms[0]]) + count(&wins[&arms[1]]);
    let mut pages_by = Map::new();
    for arm in arms {
        pages_by.insert(
            arm.clone(),
            json!(labelled.iter().filter(|(_, held)| held == arm).count()),
        );
    }
    json!({
        "briefs": briefs,
        "wins": wins,
        "decisive": decisive,
        "p": super::words::js_number(sign_test(count(&wins[&arms[0]]), count(&wins[&arms[1]]))),
        "pagesBy": pages_by,
        "total": total,
    })
}

fn label_caution(aside: &Value, arms: &[String]) -> String {
    let pages: Vec<String> = arms
        .iter()
        .filter(|arm| count(&aside["pagesBy"][arm.as_str()]) > 0)
        .map(|arm| {
            format!(
                "{} of the {} pages of {arm}",
                count(&aside["pagesBy"][arm.as_str()]),
                count(&aside["total"])
            )
        })
        .collect();
    let labelled_pages: u64 = arms
        .iter()
        .map(|arm| count(&aside["pagesBy"][arm.as_str()]))
        .sum();
    let first = &arms[0];
    let second = &arms[1];
    let decisive = count(&aside["decisive"]);
    let left = if decisive == 0 {
        "no decisive pair is left".to_owned()
    } else {
        format!(
            "{first} wins {} and {second} wins {} of the {} left, p = {}",
            count(&aside["wins"][first.as_str()]),
            count(&aside["wins"][second.as_str()]),
            plural(decisive as usize, "decisive pair"),
            text(&aside["p"])
        )
    };
    let briefs = array(aside.get("briefs"));
    let names = briefs
        .iter()
        .take(3)
        .map(text)
        .collect::<Vec<_>>()
        .join(", ");
    let more = if briefs.len() > 3 { ", ..." } else { "" };
    format!(
        "{} {} \"unreviewed\" or \"mockup\" on the page, the words a run that follows the mockup skill may write for itself, so a judge could tell which arm made them ({names}{more}). {} set aside from the word, and {left}",
        pages.join(" and "),
        if labelled_pages == 1 { "says" } else { "say" },
        if briefs.len() == 1 {
            "That pair is".to_owned()
        } else {
            format!("Those {} pairs are", briefs.len())
        }
    )
}

fn head3(list: &[String]) -> String {
    let mut text = list.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if list.len() > 3 {
        text.push_str(", ...");
    }
    text
}

pub struct ScoreOptions {
    pub min_decisive: u64,
}

/// The whole score of a bake-off, as the JSON `score --json` prints.
pub fn score_bakeoff(dir: &Path, global: &Path, options: ScoreOptions) -> Result<Value, Fail> {
    let where_ = paths(dir);
    let config = load_config(dir)?;
    if !where_.key.exists() {
        return Err(Fail::new(format!(
            "No key yet, so there is nothing to score. `100x eval bakeoff status {}` says what to run next.",
            shell_path(dir)
        )));
    }
    let checked = check_key(dir, global)?;
    let key = checked.key;
    let hash = checked.hash;
    let signed = checked.signed;
    let runs = if where_.runs.exists() {
        read_json(&where_.runs, "the run times")?
    } else {
        Value::Object(Map::new())
    };
    let leak = if where_.leak.exists() {
        Some(read_json(&where_.leak, "the leak scan")?)
    } else {
        None
    };
    let key_arms: Vec<String> = array(key.get("arms"))
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let labels_on = key.get("labels") == Some(&Value::Bool(true));
    let patterns_for = || {
        let allowed: Vec<String> = leak
            .as_ref()
            .map(|leak| {
                array(leak.get("allowed"))
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        leak_patterns(&key_arms, &allowed, labels_on)
    };
    let mut taint: Vec<Pattern> = patterns_for();
    for (word, pattern) in JUDGE_ONLY {
        taint.push(Pattern::new(word, pattern));
    }

    let arm_a = key_arms[0].clone();
    let arm_b = key_arms[1].clone();
    let mut wins: Map<String, Value> = Map::new();
    wins.insert(arm_a.clone(), json!(0));
    wins.insert(arm_b.clone(), json!(0));
    let mut ties = 0u64;
    let mut flips = 0u64;
    let mut pairs: Vec<Value> = Vec::new();
    let mut controls: Vec<Value> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut tainted: Vec<String> = Vec::new();
    let mut counts = Map::new();
    counts.insert("A".to_owned(), json!(0));
    counts.insert("B".to_owned(), json!(0));
    counts.insert("tie".to_owned(), json!(0));
    let quoted = &hash[..hash.len().min(super::blind::SEALED_LENGTH)];
    let mut unquoted_times: Vec<f64> = Vec::new();
    let mut foreign_quote: Vec<String> = Vec::new();
    for item in array(key.get("items")) {
        let id = string(item.get("id"));
        let verdicts = [
            read_verdict(dir, &id, ORDERS[0]),
            read_verdict(dir, &id, ORDERS[1]),
        ];
        for (index, verdict) in verdicts.iter().enumerate() {
            if verdict.missing {
                let invalid = verdict
                    .invalid
                    .as_deref()
                    .map(|why| format!(" ({why})"))
                    .unwrap_or_default();
                missing.push(format!("{id}-{}{invalid}", ORDERS[index]));
            } else {
                let slot = counts.get_mut(&verdict.winner).expect("a winner");
                *slot = json!(count(slot) + 1);
                if verdict.sealed.as_deref() == Some(quoted) {
                    // Written after the key was sealed.
                } else if is_foreign_quote(verdict.sealed.as_deref(), quoted) {
                    foreign_quote.push(format!("{id}-{}", ORDERS[index]));
                } else if let Some(time) = verdict.mtime_ms {
                    unquoted_times.push(time);
                }
                if let Some(named) = taint.iter().find(|entry| entry.matches(&verdict.why)) {
                    tainted.push(format!("{id}-{} names {}", ORDERS[index], named.word));
                }
            }
        }
        if verdicts.iter().any(|verdict| verdict.missing) {
            continue;
        }
        let result = decide(item, &verdicts[0], &verdicts[1]);
        if string(item.get("kind")) == "real" {
            if result.outcome == "win" {
                if let Some(winner) = &result.winner {
                    let slot = wins.get_mut(winner).expect("an arm");
                    *slot = json!(count(slot) + 1);
                }
            } else {
                ties += 1;
                if result.outcome == "flip" {
                    flips += 1;
                }
            }
            let mut pair = Map::new();
            pair.insert("id".to_owned(), json!(id));
            pair.insert(
                "brief".to_owned(),
                item.get("brief").cloned().unwrap_or(Value::Null),
            );
            pair.insert("outcome".to_owned(), json!(result.outcome));
            if let Some(winner) = &result.winner {
                pair.insert("winner".to_owned(), json!(winner));
            }
            pair.insert("sides".to_owned(), json!(result.sides));
            pair.insert(
                "why".to_owned(),
                json!(
                    verdicts
                        .iter()
                        .map(|verdict| verdict.why.clone())
                        .collect::<Vec<_>>()
                ),
            );
            pairs.push(Value::Object(pair));
        } else {
            let kind = string(item.get("kind"));
            let pass = if kind == "planted" {
                result.outcome == "win" && result.winner.as_deref() == Some("intact")
            } else {
                result.outcome != "win"
            };
            controls.push(json!({
                "id": id,
                "kind": kind,
                "pass": pass,
                "outcome": result.outcome,
                "winner": result.winner,
            }));
        }
    }

    let real_items = array(key.get("items"))
        .iter()
        .filter(|item| string(item.get("kind")) == "real")
        .count();
    let decisive = count(&wins[&arm_a]) + count(&wins[&arm_b]);
    let leader = if count(&wins[&arm_b]) > count(&wins[&arm_a]) {
        arm_b.clone()
    } else {
        arm_a.clone()
    };
    let other = if leader == arm_a {
        arm_b.clone()
    } else {
        arm_a.clone()
    };
    let p = sign_test(count(&wins[&arm_a]), count(&wins[&arm_b]));
    let interval = wilson(count(&wins[&leader]), decisive);
    let total = count(&counts["A"]) + count(&counts["B"]) + count(&counts["tie"]);
    let biased = if total >= 4 {
        let share_a = count(&counts["A"]) as f64 / total as f64;
        let share_b = count(&counts["B"]) as f64 / total as f64;
        if share_a >= 0.9 {
            Some("A")
        } else if share_b >= 0.9 {
            Some("B")
        } else {
            None
        }
    } else {
        None
    };

    let mut withheld: Vec<String> = Vec::new();
    if !missing.is_empty() {
        withheld.push(format!(
            "{} {} missing or unreadable ({}), and a partial count can hide the pairs that went the other way",
            plural(missing.len(), "verdict"),
            are(missing.len()),
            head3(&missing)
        ));
    }
    if leak.as_ref().and_then(|leak| leak.get("ok")) != Some(&Value::Bool(true)) {
        withheld.push("the leak scan did not pass, so the blind was not checked".to_owned());
    }
    if !tainted.is_empty() {
        withheld.push(format!(
            "{} {} void because the judge's reason names something it must not know ({}). Delete each such verdict.json and judge that folder again with a fresh helper",
            plural(tainted.len(), "verdict"),
            are(tainted.len()),
            head3(&tainted)
        ));
    }
    if !signed {
        withheld.push("the sealed key has no signature from this machine's 100x key, so the key could have been remade after the verdicts. The key is signed by the machine that built the pairs, so score there. Anywhere else the counts are a recount, and the word is not printed".to_owned());
    }
    if let Some(reason) = pinned_mismatch(&config) {
        withheld.push(reason);
    }
    let briefs = array(config.get("briefs"));
    let arm_names: Vec<String> = briefs
        .iter()
        .flat_map(|brief| {
            let id = string(brief.get("id"));
            key_arms.iter().map(move |arm| format!("{id}/{arm}"))
        })
        .collect();
    let ran_of = |name: &str| {
        string(
            runs.get(name)
                .and_then(|run| run.get("model"))
                .and_then(|model| model.get("ran")),
        )
    };
    let arm_unrecorded: Vec<String> = arm_names
        .iter()
        .filter(|name| ran_of(name).trim().is_empty())
        .cloned()
        .collect();
    if !arm_unrecorded.is_empty() {
        withheld.push(format!(
            "the model that ran is not recorded for {} of {} arm runs ({}), and \"ahead\" is a claim about the skill and not about a change of model. Record it with mark <key> stop --receipt <file>, the receipt Distill writes in {}/receipts",
            arm_unrecorded.len(),
            arm_names.len(),
            head3(&arm_unrecorded),
            global.display()
        ));
    }
    let judge_names: Vec<String> = array(key.get("items"))
        .iter()
        .flat_map(|item| {
            let id = string(item.get("id"));
            ORDERS.map(move |order| format!("{id}-{order}"))
        })
        .collect();
    let judge_record = |name: &str| {
        if runs.get(format!("judge/{name}")).is_some() {
            format!("judge/{name}")
        } else {
            "judge".to_owned()
        }
    };
    let judge_ran = |name: &str| ran_of(&judge_record(name));
    let judge_unrecorded: Vec<String> = judge_names
        .iter()
        .filter(|name| judge_ran(name).trim().is_empty())
        .cloned()
        .collect();
    if !judge_unrecorded.is_empty() {
        withheld.push(format!(
            "the model that judged is not recorded for {} of {} judge folders ({}). Record it with mark judge stop --receipt <file> for one judge, or mark judge/<folder> stop --receipt <file> for each folder",
            judge_unrecorded.len(),
            judge_names.len(),
            head3(&judge_unrecorded)
        ));
    }
    let judge_records: Vec<String> = first_seen(judge_names.iter().map(|name| judge_record(name)));
    let judge_models: Vec<Value> = judge_records
        .iter()
        .filter_map(|name| runs.get(name).and_then(|run| run.get("model")).cloned())
        .filter(|model| !string(model.get("ran")).trim().is_empty())
        .collect();
    let ran_by_judges: Vec<String> = first_seen(
        judge_models
            .iter()
            .map(|model| string(model.get("ran")).trim().to_owned()),
    );
    let set_by_judges: Vec<String> = first_seen(judge_models.iter().map(config_of));
    if ran_by_judges.len() > 1 {
        withheld.push(format!(
            "the judges did not all use one model ({}), so the pairs are not judged alike",
            ran_by_judges.join(" and ")
        ));
    } else if set_by_judges.len() > 1 {
        let model = &ran_by_judges[0];
        let settings = set_by_judges
            .iter()
            .map(|text| text.replace(&format!("{model}, "), ""))
            .collect::<Vec<_>>();
        withheld.push(format!(
            "the judges did not all use one setting of {model} ({}), so the pairs are not judged alike",
            settings.join(" and ")
        ));
    }
    let runs_ref = &runs;
    let arm_models: Vec<Value> = briefs
        .iter()
        .flat_map(|brief| {
            let id = string(brief.get("id"));
            key_arms
                .iter()
                .filter_map(move |arm| {
                    runs_ref
                        .get(format!("{id}/{arm}"))
                        .and_then(|run| run.get("model"))
                        .cloned()
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let ran_by_arms: Vec<String> = first_seen(
        arm_models
            .iter()
            .map(|model| string(model.get("ran")).trim().to_owned())
            .filter(|ran| !ran.is_empty()),
    );
    let set_by_arms: Vec<String> = first_seen(
        arm_models
            .iter()
            .filter(|model| !string(model.get("ran")).trim().is_empty())
            .map(config_of),
    );
    if ran_by_arms.len() > 1 {
        withheld.push(format!(
            "the arm runs did not all use one model ({}), so the pairs compare more than the skill",
            ran_by_arms.join(" and ")
        ));
    } else if set_by_arms.len() > 1 {
        let model = &ran_by_arms[0];
        let settings = set_by_arms
            .iter()
            .map(|text| text.replace(&format!("{model}, "), ""))
            .collect::<Vec<_>>();
        withheld.push(format!(
            "the arm runs did not all use one setting of {model} ({}), so the pairs compare more than the skill",
            settings.join(" and ")
        ));
    }
    let receipt_of = |name: &str| {
        let sha = string(
            runs.get(name)
                .and_then(|run| run.get("model"))
                .and_then(|model| model.get("receipt")),
        );
        receipt_state(
            global,
            &where_
                .receipts
                .join(format!("{}.json", name.replace('/', "__"))),
            &sha,
        )
    };
    let mut record_names: Vec<String> = arm_names.clone();
    for name in &judge_records {
        if !record_names.contains(name) {
            record_names.push(name.clone());
        }
    }
    record_names.retain(|name| !ran_of(name).trim().is_empty());
    let unbacked: Vec<String> = record_names
        .iter()
        .filter(|name| receipt_of(name) == "typed")
        .cloned()
        .collect();
    let foreign: Vec<String> = record_names
        .iter()
        .filter(|name| receipt_of(name) == "other-machine")
        .cloned()
        .collect();
    if !foreign_quote.is_empty() {
        withheld.push(format!(
            "{} {} a key hash that is not this key's ({}), so the key was remade after the judging",
            plural(foreign_quote.len(), "verdict"),
            if foreign_quote.len() == 1 {
                "quotes"
            } else {
                "quote"
            },
            head3(&foreign_quote)
        ));
    }
    let sealed_at = file_millis(&where_.seal).unwrap_or(0.0);
    if !unquoted_times.is_empty()
        && unquoted_times.iter().cloned().fold(f64::INFINITY, f64::min) < sealed_at
    {
        withheld.push("a verdict that does not quote the sealed key's hash is older than key.sha256. Either the key was sealed after the judging, or this folder is a copy, which loses file times. Score in the folder that did the judging, or judge again with the ask.md that pairs wrote, which asks for the hash".to_owned());
    }
    let planted: Vec<&Value> = controls
        .iter()
        .filter(|control| string(control.get("kind")) == "planted")
        .collect();
    let identical: Vec<&Value> = controls
        .iter()
        .filter(|control| string(control.get("kind")) == "identical")
        .collect();
    let judge_trusted = !planted.is_empty()
        && !identical.is_empty()
        && controls
            .iter()
            .all(|control| control.get("pass") == Some(&Value::Bool(true)));
    if missing.is_empty() && !judge_trusted {
        let failed: Vec<&str> = controls
            .iter()
            .filter(|control| control.get("pass") != Some(&Value::Bool(true)))
            .map(|control| {
                if string(control.get("kind")) == "planted" {
                    "did not pick the intact page over its blurred copy in both orders"
                } else {
                    "picked a winner between two identical pages"
                }
            })
            .collect();
        withheld.push(format!(
            "judge not trusted: it {}",
            if failed.is_empty() {
                "was not given both controls".to_owned()
            } else {
                failed.join(" and ")
            }
        ));
    }

    let mut labelled: Vec<(String, String)> = Vec::new();
    if !labels_on {
        for item in array(key.get("items"))
            .iter()
            .filter(|item| string(item.get("kind")) == "real")
        {
            let brief = string(item.get("brief"));
            for arm in &key_arms {
                let folder = arm_folder(dir, &key_arms, &brief, arm);
                if folder.exists()
                    && !scan_for_leaks(&folder, &label_patterns(), true)?
                        .hits
                        .is_empty()
                {
                    labelled.push((brief.clone(), arm.clone()));
                }
            }
        }
    }
    let aside = (!labelled.is_empty()).then(|| set_aside(&labelled, real_items, &pairs, &key_arms));
    let (counted_wins, counted_decisive, counted_p) = match &aside {
        Some(aside) => (
            aside["wins"].clone(),
            count(&aside["decisive"]),
            number(aside.get("p")).unwrap_or(1.0),
        ),
        None => (Value::Object(wins.clone()), decisive, p),
    };
    let leads = counted_decisive >= options.min_decisive
        && counted_p < ALPHA
        && count(&counted_wins[&leader]) > count(&counted_wins[&other]);
    let unbacked_text = format!(
        "the model of {} of {} records ({}) is typed by hand and no receipt Distill wrote for the helper backs it",
        unbacked.len(),
        record_names.len(),
        head3(&unbacked)
    );
    let foreign_text = format!(
        "the receipts behind {} of {} records ({}) carry a signature that this machine's 100x key does not verify (signed on another machine, or changed since it was signed), so this machine cannot check them. They are not typed by hand",
        foreign.len(),
        record_names.len(),
        head3(&foreign)
    );
    if !unbacked.is_empty() && leads {
        withheld.push(format!(
            "{unbacked_text}, so a lead for {leader} would be a claim about a model nobody checked. Record each run with mark <key> stop --receipt <file>"
        ));
    }
    if !foreign.is_empty() && leads {
        withheld.push(format!(
            "{foreign_text}, so a lead for {leader} cannot be confirmed here. Score on the machine that signed them"
        ));
    }

    let verdict = if !withheld.is_empty() {
        json!({ "word": "not shown", "withheld": true, "reasons": withheld })
    } else if leads {
        json!({ "word": "ahead", "arm": leader, "withheld": false, "reasons": [] })
    } else {
        let n = counted_decisive;
        let kept = aside.as_ref().map_or(String::new(), |aside| {
            format!(
                "{} {} set aside for a label on the page, so ",
                plural(array(aside.get("briefs")).len(), "pair"),
                are(array(aside.get("briefs")).len())
            )
        });
        let why = not_shown_reason(n, options.min_decisive, counted_p, aside.is_some());
        json!({ "word": "not shown", "withheld": false, "reasons": [format!("{kept}{why}")] })
    };

    let mut models = Map::new();
    if let Some(runs) = runs.as_object() {
        for (name, run) in runs {
            if let Some(model) = run.get("model").filter(|model| !model.is_null()) {
                let mut entry = model.as_object().cloned().unwrap_or_default();
                entry.insert("backed".to_owned(), json!(receipt_of(name) == "backed"));
                entry.insert(
                    "otherMachine".to_owned(),
                    json!(receipt_of(name) == "other-machine"),
                );
                models.insert(name.clone(), Value::Object(entry));
            }
        }
    }
    let mut cautions: Vec<String> = Vec::new();
    if !unbacked.is_empty() && !leads {
        cautions.push(unbacked_text.clone());
    }
    if !foreign.is_empty() && !leads {
        cautions.push(foreign_text.clone());
    }
    let off: Vec<&Value> = arm_models
        .iter()
        .filter(|model| {
            let requested = string(model.get("requested"));
            let ran = string(model.get("ran"));
            !requested.is_empty() && !ran.is_empty() && !same_model(&requested, &ran)
        })
        .collect();
    if !off.is_empty() {
        let rans = first_seen(off.iter().map(|model| string(model.get("ran"))));
        let asked = first_seen(off.iter().map(|model| string(model.get("requested"))));
        cautions.push(format!(
            "{} did not run the model that was chosen ({} ran, {} was asked for)",
            plural(off.len(), "arm run"),
            rans.join(" and "),
            asked.join(" and ")
        ));
    }
    let judge_off: Vec<(&String, &Value)> = runs
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, run)| {
            (name.as_str() == "judge" || name.starts_with("judge/"))
                && run.get("model").is_some_and(|model| {
                    let requested = string(model.get("requested"));
                    let ran = string(model.get("ran"));
                    !requested.is_empty() && !ran.is_empty() && !same_model(&requested, &ran)
                })
        })
        .collect();
    if !judge_off.is_empty() {
        let head = if judge_off.len() == 1 && judge_off[0].0.as_str() == "judge" {
            "the judge ran".to_owned()
        } else {
            format!("{} ran", plural(judge_off.len(), "judge record"))
        };
        let rans = first_seen(
            judge_off
                .iter()
                .map(|(_, run)| string(run.get("model").and_then(|model| model.get("ran")))),
        );
        let asked = first_seen(
            judge_off
                .iter()
                .map(|(_, run)| string(run.get("model").and_then(|model| model.get("requested")))),
        );
        cautions.push(format!(
            "{head} {}, not the {} that was asked for",
            rans.join(" and "),
            asked.join(" and ")
        ));
    }
    let judge_ran_models: Vec<String> = first_seen(
        runs.as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.as_str() == "judge" || name.starts_with("judge/"))
            .filter_map(|(_, run)| {
                let ran = string(run.get("model").and_then(|model| model.get("ran")));
                (!ran.is_empty()).then(|| ran.trim().to_owned())
            }),
    );
    let shared: Vec<String> = judge_ran_models
        .into_iter()
        .filter(|model| ran_by_arms.iter().any(|arm| same_model(arm, model)))
        .collect();
    if !shared.is_empty() {
        cautions.push(format!(
            "the judge ran {}, the same model as the arms, so it may prefer its own taste, and the controls show only that it can see",
            shared.join(" and ")
        ));
    }
    if let Some(aside) = &aside {
        cautions.push(label_caution(aside, &key_arms));
    }
    let edits: Vec<String> = leak
        .as_ref()
        .map(|leak| {
            array(leak.get("edits"))
                .iter()
                .filter_map(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(|text| text.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    if !edits.is_empty() {
        let mut shown = edits.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
        if edits.len() > 3 {
            shown.push_str("; ...");
        }
        cautions.push(format!(
            "{} {} made by hand to the arm pages before the judging, to clear the leak scan ({shown}), so a judged page is not exactly what its arm made",
            plural(edits.len(), "change"),
            if edits.len() == 1 { "was" } else { "were" }
        ));
    }

    let mut minutes = Map::new();
    let mut tokens = Map::new();
    for arm in &key_arms {
        let times = run_minutes(&runs, &config, arm);
        minutes.insert(
            arm.clone(),
            json!({
                "median": median(&times).map(super::words::js_number),
                "runs": times.iter().map(|minutes| super::words::js_number(*minutes)).collect::<Vec<_>>()
            }),
        );
        let tokens_for = briefs
            .iter()
            .filter_map(|brief| {
                number(
                    runs.get(format!("{}/{arm}", string(brief.get("id"))))
                        .and_then(|run| run.get("tokens")),
                )
            })
            .map(super::words::js_number)
            .collect::<Vec<_>>();
        tokens.insert(arm.clone(), Value::Array(tokens_for));
    }

    let result = json!({
        "arms": key_arms,
        "keyHash": hash,
        "realPairs": real_items,
        "wins": wins,
        "ties": ties,
        "flips": flips,
        "decisive": decisive,
        "leader": leader,
        "p": super::words::js_number(p),
        "interval": interval.map(|(low, high)| json!([super::words::js_number(low), super::words::js_number(high)])),
        "pairs": pairs,
        "controls": controls,
        "judgeTrusted": judge_trusted,
        "missing": missing,
        "voided": tainted,
        "positionBias": biased.map(|side| json!({ "side": side, "of": total, "times": counts[side] })),
        "verdict": verdict,
        "minutes": minutes,
        "tokens": tokens,
        "renderScanned": key.get("rendered") == Some(&Value::Bool(true)),
        "models": models,
        "cautions": cautions,
        "blanks": array(key.get("blank")).iter().map(|run| format!("{}/{}", string(run.get("brief")), string(run.get("arm")))).collect::<Vec<_>>(),
        "pathWords": path_words(&where_.judge, &patterns_for()),
        "labelsScanned": labels_on,
        "setAside": aside,
        "ranked": [leader, other],
    });
    let headline = headline(&result);
    let mut result = result;
    result["headline"] = json!(headline);
    Ok(result)
}

fn ranked(result: &Value) -> Vec<String> {
    array(result.get("ranked")).iter().map(text).collect()
}

pub fn counts_line(result: &Value) -> String {
    let ranked = ranked(result);
    let first = &ranked[0];
    let second = &ranked[1];
    let wins = result.get("wins").cloned().unwrap_or(Value::Null);
    let flips = count(&result["flips"]);
    let blanks = array(result.get("blanks")).len();
    let notes: Vec<String> = [
        (flips > 0).then(|| format!("{flips} flipped with the order")),
        (blanks > 0).then(|| format!("{} left no page", plural(blanks, "run"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    format!(
        "{first} won {} of {}, {second} won {}, {} tied{}",
        count(&wins[first.as_str()]),
        plural(count(&result["realPairs"]) as usize, "pair"),
        count(&wins[second.as_str()]),
        count(&result["ties"]),
        if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join(", "))
        }
    )
}

pub struct Standing {
    pub counts: String,
    pub verdict: String,
    pub bullets: Vec<String>,
    pub cautions: Vec<String>,
}

pub fn standing(result: &Value) -> Standing {
    let verdict = &result["verdict"];
    let withheld = verdict.get("withheld") == Some(&Value::Bool(true));
    let word = string(verdict.get("word"));
    let reasons: Vec<String> = array(verdict.get("reasons")).iter().map(text).collect();
    let (verdict_text, bullets) = if withheld {
        (
            "withheld. No verdict can be printed, because:".to_owned(),
            reasons.clone(),
        )
    } else if word == "ahead" {
        (
            format!(
                "{} is ahead. {}, exact two-sided sign test p = {}.",
                string(verdict.get("arm")),
                plural(count(&result["decisive"]) as usize, "decisive pair"),
                text(&result["p"])
            ),
            Vec::new(),
        )
    } else {
        (
            format!(
                "not shown. {}.",
                reasons.first().cloned().unwrap_or_default()
            ),
            Vec::new(),
        )
    };
    Standing {
        counts: format!("{}.", counts_line(result)),
        verdict: verdict_text,
        bullets,
        cautions: array(result.get("cautions")).iter().map(text).collect(),
    }
}

pub fn headline(result: &Value) -> String {
    let counts = counts_line(result);
    let verdict = &result["verdict"];
    if verdict.get("withheld") == Some(&Value::Bool(true)) {
        let reasons: Vec<String> = array(verdict.get("reasons")).iter().map(text).collect();
        return format!(
            "{counts}. Not shown, and no verdict can be printed: {}.",
            reasons.join("; ")
        );
    }
    let cautions: Vec<String> = array(result.get("cautions")).iter().map(text).collect();
    let caution = if cautions.is_empty() {
        String::new()
    } else {
        format!(" Caution: {}.", cautions.join("; "))
    };
    if string(verdict.get("word")) == "ahead" {
        return format!(
            "{counts}. {} is ahead: {} decisive pairs, exact two-sided sign test p = {}.{caution}",
            string(verdict.get("arm")),
            count(&result["decisive"]),
            text(&result["p"])
        );
    }
    let reasons: Vec<String> = array(verdict.get("reasons")).iter().map(text).collect();
    format!(
        "{counts}. Not shown: {}.{caution}",
        reasons.first().cloned().unwrap_or_default()
    )
}

pub fn control_words(control: &Value) -> String {
    let outcome = string(control.get("outcome"));
    let did = if outcome == "tie" {
        "no winner".to_owned()
    } else if outcome == "flip" {
        "picked by place, not by page".to_owned()
    } else if string(control.get("kind")) == "planted" {
        format!(
            "picked the {} page in both orders",
            string(control.get("winner"))
        )
    } else {
        "picked one of two identical pages in both orders".to_owned()
    };
    format!(
        "{} ({did})",
        if control.get("pass") == Some(&Value::Bool(true)) {
            "passed"
        } else {
            "failed"
        }
    )
}

pub fn pair_words(pair: &Value) -> String {
    match string(pair.get("outcome")).as_str() {
        "win" => format!("{} won in both orders", string(pair.get("winner"))),
        "flip" => {
            "flip: each order picked the page in its own A place, counted as a tie".to_owned()
        }
        _ => "tie".to_owned(),
    }
}

fn effort_limit(result: &Value, config: &Value) -> Vec<String> {
    let arms = array(result.get("arms"));
    let median_of = |arm: &Value| {
        number(
            result
                .get("minutes")
                .and_then(|minutes| minutes.get(text(arm)))
                .and_then(|minutes| minutes.get("median")),
        )
    };
    let (Some(a), Some(b)) = (median_of(&arms[0]), median_of(&arms[1])) else {
        return Vec::new();
    };
    if (a - b).abs() < 1.0 || a.max(b) < 2.0 * a.min(b) {
        return Vec::new();
    }
    vec![format!(
        "- The arms did not work equally long. Median time: {} {}, {} {}, against {} min asked for. The pairs compare what each made in the time it took.",
        text(&arms[0]),
        duration(a),
        text(&arms[1]),
        duration(b),
        count(&config["minutes"])
    )]
}

fn source_words(model: &Value) -> String {
    if model.get("backed") == Some(&Value::Bool(true)) {
        "receipt from the SDK result".to_owned()
    } else if model.get("otherMachine") == Some(&Value::Bool(true)) {
        "receipt this machine cannot verify, signed elsewhere or changed since".to_owned()
    } else {
        match string(model.get("source")).as_str() {
            "sdk" => "typed by hand, said to be the SDK result".to_owned(),
            "app" => "typed by hand, said to be read from the app".to_owned(),
            _ => "typed by hand, not verified".to_owned(),
        }
    }
}

fn model_with_settings(model: &Value) -> String {
    let ran = model
        .get("ran")
        .filter(|ran| !ran.is_null())
        .map(text)
        .unwrap_or_else(|| "not recorded".to_owned());
    let params = object(model.get("params")).cloned().unwrap_or_default();
    if params.is_empty() {
        ran
    } else {
        format!(
            "{ran} at {}",
            params
                .iter()
                .map(|(id, value)| format!("{id} {}", text(value)))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Why a count did not reach "ahead", with the words upstream prints.
fn not_shown_reason(n: u64, min_decisive: u64, p: f64, aside: bool) -> String {
    if n < min_decisive {
        if aside {
            format!(
                "{} {} left and {} {} needed",
                plural(n as usize, "decisive pair"),
                are(n as usize),
                min_decisive,
                are(min_decisive as usize)
            )
        } else {
            format!(
                "{}, {} {} needed",
                plural(n as usize, "decisive pair"),
                min_decisive,
                are(min_decisive as usize)
            )
        }
    } else {
        format!(
            "p = {p} over {}{}{}, not under {ALPHA}",
            if aside { "the " } else { "" },
            plural(n as usize, "decisive pair"),
            if aside { " left" } else { "" }
        )
    }
}

fn pct(value: f64) -> String {
    to_fixed(value, 3)
}

/// The whole `report.md` of a bake-off.
pub fn bakeoff_report(result: &Value, config: &Value) -> String {
    let ranked = ranked(result);
    let first = &ranked[0];
    let now = standing(result);
    let mut lines = vec![
        "# Bake-off report".to_owned(),
        String::new(),
        now.counts.clone(),
        String::new(),
        format!("**Verdict:** {}", now.verdict),
        String::new(),
    ];
    if !now.bullets.is_empty() {
        lines.extend(now.bullets.iter().map(|reason| format!("- {reason}.")));
        lines.push(String::new());
    }
    if !now.cautions.is_empty() {
        lines.push("**Caution:**".to_owned());
        lines.push(String::new());
        lines.extend(now.cautions.iter().map(|caution| format!("- {caution}.")));
        lines.push(String::new());
    }
    lines.push(format!(
        "The word is \"ahead\" only with at least {MIN_DECISIVE} decisive pairs, p under {ALPHA}, a judge that passed both controls and a key sealed before the judging."
    ));
    lines.push(String::new());
    let decisive = count(&result["decisive"]);
    if decisive > 0 {
        let interval = array(result.get("interval"));
        lines.push(format!(
            "{} {} {} won {}. Exact two-sided sign test p = {}. 95% Wilson interval for that share, {} to {}.{}",
            if result.get("setAside").is_some_and(|value| !value.is_null()) {
                "Counting every pair, including the ones set aside: of"
            } else {
                "Of"
            },
            plural(decisive as usize, "decisive pair"),
            first,
            count(&result["wins"][first.as_str()]),
            text(&result["p"]),
            pct(number(interval.first()).unwrap_or(0.0)),
            pct(number(interval.get(1)).unwrap_or(0.0)),
            if result.get("setAside").is_some_and(|value| !value.is_null()) {
                " The word is not worked from this count."
            } else {
                ""
            }
        ));
        lines.push(String::new());
    } else {
        lines.push("No pair was decisive, so there is no test to run and no interval.".to_owned());
        lines.push(String::new());
    }
    if let Some(bias) = result.get("positionBias").filter(|bias| !bias.is_null()) {
        lines.push(format!(
            "Position bias. The judge said {} in {} of {} verdicts, so most pairs read as ties. A judge that follows the place and not the page cannot rank two arms.",
            string(bias.get("side")),
            count(&bias["times"]),
            count(&bias["of"])
        ));
        lines.push(String::new());
    }
    lines.push("## Pairs".to_owned());
    lines.push(String::new());
    let pairs = array(result.get("pairs"));
    if !pairs.is_empty() {
        lines.push("| pair | brief | result |".to_owned());
        lines.push("|---|---|---|".to_owned());
        for pair in pairs {
            lines.push(format!(
                "| {} | {} | {} |",
                string(pair.get("id")),
                string(pair.get("brief")),
                pair_words(pair)
            ));
        }
    } else {
        let missing: Vec<String> = array(result.get("missing")).iter().map(text).collect();
        let mut line = "No pair has both its verdicts yet.".to_owned();
        if !missing.is_empty() {
            let more = if missing.len() > 3 {
                format!(", and {} more", missing.len() - 3)
            } else {
                String::new()
            };
            line.push_str(&format!(
                " Missing: {}{more}.",
                missing
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push(line);
    }
    let blanks: Vec<String> = array(result.get("blanks")).iter().map(text).collect();
    if !blanks.is_empty() {
        lines.push(String::new());
        lines.push("## Runs that left no page".to_owned());
        lines.push(String::new());
        lines.push(format!(
            "{}. A run that ends with no index.html failed, and it stays in the count. A blank page stood in for it in the judge folders, in both orders, and the arm's own folder was not touched.",
            blanks.join(", ")
        ));
    }
    lines.push(String::new());
    lines.push("## Controls, can the judge see?".to_owned());
    lines.push(String::new());
    let controls = array(result.get("controls"));
    if !controls.is_empty() {
        lines.push("| control | what it is | result |".to_owned());
        lines.push("|---|---|---|".to_owned());
        for control in controls {
            lines.push(format!(
                "| {} | {} | {} |",
                string(control.get("id")),
                if string(control.get("kind")) == "planted" {
                    "a page beside a blurred copy of itself. The intact page must win in both orders"
                } else {
                    "the same page twice. No winner is the right answer"
                },
                control_words(control)
            ));
        }
    } else {
        lines.push("No control has both its verdicts yet.".to_owned());
    }
    lines.push(String::new());
    lines.push(if result.get("judgeTrusted") == Some(&Value::Bool(true)) {
        "The judge passed both controls.".to_owned()
    } else {
        "The judge did not pass both controls, or one was missing. It is not trusted, and no verdict is printed from its pairs.".to_owned()
    });
    lines.push(String::new());
    lines.push("## Time and models".to_owned());
    lines.push(String::new());
    lines.push("| arm | median time | runs | model asked for | model that ran |".to_owned());
    lines.push("|---|---|---|---|---|".to_owned());
    let models = result.get("models").cloned().unwrap_or(Value::Null);
    for arm in array(result.get("arms")) {
        let name = text(arm);
        let asked: Vec<String> = first_seen(
            array(config.get("briefs"))
                .iter()
                .filter_map(|brief| {
                    models
                        .get(format!("{}/{name}", string(brief.get("id"))))
                        .and_then(|model| model.get("requested"))
                        .map(text)
                })
                .filter(|value| !value.is_empty()),
        );
        let ran: Vec<String> = first_seen(array(config.get("briefs")).iter().filter_map(|brief| {
            models
                .get(format!("{}/{name}", string(brief.get("id"))))
                .map(|model| format!("{} ({})", model_with_settings(model), source_words(model)))
        }));
        let minutes = result.get("minutes").and_then(|minutes| minutes.get(&name));
        let times: Vec<String> = array(minutes.and_then(|minutes| minutes.get("runs")))
            .iter()
            .filter_map(Value::as_f64)
            .map(duration)
            .collect();
        lines.push(format!(
            "| {name} | {} | {} | {} | {} |",
            duration(number(minutes.and_then(|minutes| minutes.get("median"))).unwrap_or(f64::NAN)),
            if times.is_empty() {
                "-".to_owned()
            } else {
                times.join(", ")
            },
            if asked.is_empty() {
                "not recorded".to_owned()
            } else {
                asked.join(", ")
            },
            if ran.is_empty() {
                "not recorded".to_owned()
            } else {
                ran.join(", ")
            }
        ));
    }
    let judge_records: Vec<Value> = object(result.get("models"))
        .into_iter()
        .flatten()
        .filter(|(name, _)| name.as_str() == "judge" || name.starts_with("judge/"))
        .map(|(_, model)| model.clone())
        .collect();
    if !judge_records.is_empty() {
        let mut groups: Vec<(String, usize)> = Vec::new();
        for model in &judge_records {
            let asked = model
                .get("requested")
                .filter(|value| !value.is_null())
                .map(text)
                .unwrap_or_else(|| "not recorded".to_owned());
            let text = format!(
                "Asked for {asked}, ran {}, {}",
                model_with_settings(model),
                source_words(model)
            );
            match groups.iter_mut().find(|(known, _)| *known == text) {
                Some((_, count)) => *count += 1,
                None => groups.push((text, 1)),
            }
        }
        lines.push(String::new());
        lines.push(format!(
            "Judge model. {}.",
            groups
                .into_iter()
                .map(|(text, count)| format!(
                    "{text}{}",
                    if judge_records.len() > 1 {
                        format!(" ({})", plural(count, "record"))
                    } else {
                        String::new()
                    }
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let mismatched: Vec<(&String, &Value)> = object(result.get("models"))
        .into_iter()
        .flatten()
        .filter(|(_, model)| {
            let requested = string(model.get("requested"));
            let ran = string(model.get("ran"));
            !requested.is_empty() && !ran.is_empty() && !same_model(&requested, &ran)
        })
        .collect();
    if !mismatched.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "Model mismatch. {}.",
            mismatched
                .iter()
                .map(|(name, model)| format!(
                    "{name} asked for {} and ran {}",
                    string(model.get("requested")),
                    string(model.get("ran"))
                ))
                .collect::<Vec<_>>()
                .join(". ")
        ));
    }
    let tokens: Vec<String> = array(result.get("arms"))
        .iter()
        .map(|arm| {
            let name = text(arm);
            let values: Vec<String> =
                array(result.get("tokens").and_then(|tokens| tokens.get(&name)))
                    .iter()
                    .map(text)
                    .collect();
            format!(
                "{name} {}",
                if values.is_empty() {
                    "not recorded".to_owned()
                } else {
                    values.join(", ")
                }
            )
        })
        .collect();
    lines.push(String::new());
    lines.push(format!("Tokens per run. {}.", tokens.join("; ")));
    lines.push(String::new());
    lines.push("## Limits".to_owned());
    lines.push(String::new());
    lines.push(format!(
        "- {}. A sign test cannot go under {ALPHA} with fewer than {MIN_DECISIVE} decisive pairs, even when one arm wins every one.",
        plural(count(&result["realPairs"]) as usize, "real pair")
    ));
    lines.push(
        "- One trial per brief and arm. A second run of the same arm can land on the other side."
            .to_owned(),
    );
    lines.extend(effort_limit(result, config));
    lines.push("- The judge is a model reading pages. A judge of the same family as an arm can share its taste, and the controls show only that it can see.".to_owned());
    lines.push("- The key sits outside the folders the judge is pointed at, with its hash saved first. A judge on the same machine that goes looking for it can find it.".to_owned());
    let labels = if result.get("labelsScanned") == Some(&Value::Bool(true)) {
        " It refuses the words \"unreviewed\" and \"mockup\" too, which the mockup skill uses for itself."
    } else {
        ""
    };
    let rendered = if result.get("renderScanned") == Some(&Value::Bool(true)) {
        "The pages were photographed, and the text each page showed once it ran was scanned too. The page title and an attribute are not in that text, so a name a script puts there would pass, and so would a picture that shows an arm name."
    } else {
        "It does not run a page, so a name that a script builds in the browser would pass it, and so would a picture that shows an arm name."
    };
    lines.push(format!(
        "- The leak scan reads what each file holds and what it is called, and searches a binary file for every name, though a compressed picture is not searched for 100x.{labels} {rendered}"
    ));
    let path_words: Vec<String> = array(result.get("pathWords")).iter().map(text).collect();
    if !path_words.is_empty() {
        lines.push(format!(
            "- The path to the judge folders holds {}. A judge sees its own path, so it could tell that a skill was part of this, though not which arm used it.",
            path_words.join(", ")
        ));
    }
    lines.push(String::new());
    let protocol = string(config.get("protocol"));
    lines.push(format!(
        "Key hash {}.{}",
        string(result.get("keyHash")),
        if protocol.is_empty() {
            String::new()
        } else {
            format!(
                " Protocol text hash {}, the hash of evals/PROTOCOL.md when this run was made.",
                first_units(&protocol, 16)
            )
        }
    ));
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_follow_the_order_and_a_flip_is_not_a_win() {
        assert_eq!(side_for("o1", "A"), "first");
        assert_eq!(side_for("o2", "A"), "second");
        assert_eq!(side_for("o1", "tie"), "tie");
        let item = json!({ "first": "one", "second": "two" });
        let win = Decided {
            outcome: "win",
            winner: Some("one".to_owned()),
            sides: ["first".to_owned(), "first".to_owned()],
        };
        assert_eq!(win.winner, Some(text(&item["first"])));
        let first = Verdict {
            missing: false,
            invalid: None,
            winner: "A".to_owned(),
            why: String::new(),
            sealed: None,
            mtime_ms: None,
        };
        let second = Verdict {
            missing: false,
            invalid: None,
            winner: "B".to_owned(),
            why: String::new(),
            sealed: None,
            mtime_ms: None,
        };
        assert_eq!(decide(&item, &first, &second).outcome, "win");
    }

    #[test]
    fn a_count_short_of_ahead_says_are_and_left_as_upstream_does() {
        assert_eq!(
            not_shown_reason(3, 6, 0.5, false),
            "3 decisive pairs, 6 are needed"
        );
        assert_eq!(
            not_shown_reason(1, 6, 0.5, false),
            "1 decisive pair, 6 are needed"
        );
        assert_eq!(
            not_shown_reason(3, 6, 0.5, true),
            "3 decisive pairs are left and 6 are needed"
        );
        assert_eq!(
            not_shown_reason(6, 6, 0.03125, false),
            "p = 0.03125 over 6 decisive pairs, not under 0.05"
        );
        assert_eq!(
            not_shown_reason(6, 6, 0.5, true),
            "p = 0.5 over the 6 decisive pairs left, not under 0.05"
        );
    }

    #[test]
    fn a_verdict_without_a_winner_says_undefined_as_upstream_does() {
        let temp = tempfile::tempdir().expect("tempdir");
        let folder = temp.path().join("judge").join("pair-01-o1");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(folder.join("verdict.json"), r#"{"why":"nothing"}"#).expect("verdict");
        let missing = read_verdict(temp.path(), "pair-01", "o1");
        assert_eq!(
            missing.invalid.as_deref(),
            Some("winner is undefined, it must be \"A\", \"B\" or \"tie\"")
        );
        fs::write(folder.join("verdict.json"), r#"{"winner":null}"#).expect("verdict");
        let null = read_verdict(temp.path(), "pair-01", "o1");
        assert_eq!(
            null.invalid.as_deref(),
            Some("winner is null, it must be \"A\", \"B\" or \"tie\"")
        );
    }

    #[test]
    fn a_key_that_did_not_come_from_this_tool_is_refused() {
        assert!(parse_key(r#"{"version":2}"#).is_err());
        assert!(
            parse_key(r#"{"version":1,"arms":["a","a"],"items":[]}"#)
                .expect_err("arms")
                .message
                .contains("two different names")
        );
    }

    #[test]
    fn a_pair_without_a_kind_prints_undefined() {
        let error = parse_key(r#"{"version":1,"arms":["a","b"],"items":[{"id":"pair-01"}]}"#)
            .expect_err("missing kind");
        assert!(error.message.contains("pair-01 has kind undefined"));
    }

    #[test]
    fn an_empty_sealed_value_is_not_a_foreign_quote() {
        assert!(!is_foreign_quote(Some(""), "abc"));
        assert!(!is_foreign_quote(Some("abc"), "abc"));
        assert!(!is_foreign_quote(None, "abc"));
        assert!(is_foreign_quote(Some("def"), "abc"));
    }

    #[test]
    fn a_protocol_hash_cuts_utf16_units_not_bytes() {
        let protocol = format!("a{}", "é".repeat(20));
        let cut = first_units(&protocol, 16);
        assert_eq!(cut.encode_utf16().count(), 16);
        assert!(protocol.starts_with("aé"));
    }

    #[test]
    fn a_judge_reason_beside_a_non_ascii_letter_still_voids_the_verdict() {
        let taint: Vec<Pattern> = JUDGE_ONLY
            .iter()
            .map(|(word, pattern)| Pattern::new(word, pattern))
            .collect();
        assert!(
            taint.iter().any(|entry| entry.matches("我看了key.json")),
            "an ASCII word boundary sees the k after 了"
        );
        assert!(
            taint.iter().any(|entry| entry.matches("我看了tasks/b-1")),
            "an ASCII word boundary sees the t after 了"
        );
        assert!(
            !taint.iter().any(|entry| entry.matches("key.jsonx")),
            "the closing boundary is still a word boundary"
        );
    }

    #[test]
    fn first_seen_keeps_the_order_of_the_first_appearance() {
        assert_eq!(
            first_seen(["zulu".to_owned(), "alpha".to_owned(), "zulu".to_owned()]),
            vec!["zulu".to_owned(), "alpha".to_owned()]
        );
    }
}
