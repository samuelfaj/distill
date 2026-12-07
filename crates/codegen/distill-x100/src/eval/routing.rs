// Modified for Distill by Samuel Fajreldines, 2026.
//! Routing evals: does a model that reads only skill names and descriptions
//! pick the right one (upstream `lib/eval/routing.mjs`). The prompts and the
//! list of skills are the embedded `evals/triggers.json` and `skills/`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use crate::Fail;

use super::receipt::sha256_hex;
use super::words::{plural, to_fixed, wrap};

pub const NONE: &str = "none";
pub const SETS: [&str; 3] = ["tune", "holdout", "all"];
pub const WRONG_SHOWN: usize = 15;

#[derive(Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
}

fn frontmatter_description(text: &str) -> String {
    let Some(rest) = text.strip_prefix("---\n") else {
        return String::new();
    };
    let head = rest.split("\n---\n").next().unwrap_or("");
    for line in head.lines() {
        if let Some(value) = line.strip_prefix("description:") {
            let value = value.trim();
            if let Some(inner) = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
            {
                return inner.replace("\\\"", "\"");
            }
            if let Some(inner) = value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
            {
                return inner.replace("''", "'");
            }
            return value.to_owned();
        }
    }
    String::new()
}

/// The skills this build embeds, by the description in their `SKILL.md`.
pub fn installed_skills() -> Vec<Skill> {
    let mut skills: Vec<Skill> = crate::embedded::skill_sources()
        .into_iter()
        .map(|(name, prefix)| {
            let text = crate::embedded::text(&format!("{prefix}SKILL.md")).unwrap_or_default();
            Skill {
                name,
                description: frontmatter_description(text),
            }
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

fn triggers_text(file: Option<&Path>) -> Result<String, Fail> {
    match file {
        Some(file) => fs::read_to_string(file).map_err(|error| {
            Fail::new(format!(
                "Could not read the routing prompts at {}: {error}",
                file.display()
            ))
        }),
        None => Ok(crate::embedded::text("evals/triggers.json")
            .unwrap_or_default()
            .to_owned()),
    }
}

fn where_file(file: Option<&Path>) -> String {
    match file {
        Some(file) => file.display().to_string(),
        None => "evals/triggers.json".to_owned(),
    }
}

pub fn load_triggers(file: Option<&Path>, skills: &[Skill]) -> Result<Value, Fail> {
    let text = triggers_text(file)?;
    let data: Value = serde_json::from_str(&text).map_err(|error| {
        Fail::new(format!(
            "Could not read the routing prompts at {}: {error}",
            where_file(file)
        ))
    })?;
    let where_ = where_file(file);
    let real: BTreeSet<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
    if let Some(distractors) = data.get("distractors")
        && !distractors.is_array()
    {
        return Err(Fail::new(format!(
            "{where_}: distractors must be a list of {{ name, description }}."
        )));
    }
    let mut seen: BTreeSet<String> = real.iter().map(|name| (*name).to_owned()).collect();
    for distractor in data
        .get("distractors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = distractor.get("name").and_then(Value::as_str).unwrap_or("");
        if name.trim().is_empty() {
            return Err(Fail::new(format!("{where_}: a distractor has no name.")));
        }
        if seen.contains(name) {
            return Err(Fail::new(format!(
                "{where_}: the distractor \"{name}\" has the name of {}, so the list a model chooses from would hold it twice.",
                if real.contains(name) {
                    "a skill in skills/"
                } else {
                    "another distractor"
                }
            )));
        }
        seen.insert(name.to_owned());
    }
    let names: BTreeSet<String> = seen;
    let mut ids = BTreeSet::new();
    for prompt in data
        .get("prompts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = prompt.get("id").and_then(Value::as_str).unwrap_or("");
        let at = format!(
            "{where_}, prompt {}",
            if id.is_empty() { "(no id)" } else { id }
        );
        if id.is_empty() || !ids.insert(id.to_owned()) {
            return Err(Fail::new(format!("{at}: the id is missing or repeated.")));
        }
        let set = prompt.get("set");
        if !matches!(set.and_then(Value::as_str), Some("tune" | "holdout")) {
            return Err(Fail::new(format!(
                "{at}: set is \"{}\", it must be tune or holdout.",
                js_text(set)
            )));
        }
        let text = prompt.get("text").and_then(Value::as_str).unwrap_or("");
        if text.trim().is_empty() {
            return Err(Fail::new(format!("{at}: the text is empty.")));
        }
        if !prompt.get("expect").is_some_and(Value::is_null) {
            let expect = prompt.get("expect").map(shown).unwrap_or_default();
            if !names.contains(&expect) {
                return Err(Fail::new(format!(
                    "{at}: expect \"{expect}\" is not a skill or a distractor. Use null for no skill."
                )));
            }
        }
        if let Some(near) = prompt.get("near") {
            let near = js_text(Some(near));
            if !real.contains(near.as_str()) {
                return Err(Fail::new(format!(
                    "{at}: near \"{near}\" is not a skill in skills/."
                )));
            }
        }
    }
    Ok(data)
}

fn shown(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

/// A value as a JavaScript template string shows it, for messages upstream
/// builds from undefined and null fields.
fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
    }
}

pub fn select_prompts(triggers: &Value, set: &str) -> Result<Vec<Value>, Fail> {
    if !SETS.contains(&set) {
        return Err(Fail::new(format!(
            "--set is tune, holdout or all. Got \"{set}\"."
        )));
    }
    let chosen: Vec<Value> = triggers
        .get("prompts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|prompt| set == "all" || prompt.get("set").and_then(Value::as_str) == Some(set))
        .cloned()
        .collect();
    if chosen.is_empty() {
        return Err(Fail::new(format!(
            "The {set} set holds no messages, so there is nothing to stage or score. An accuracy over 0 messages is no number."
        )));
    }
    Ok(chosen)
}

/// The list a model chooses from, alphabetical with nothing marking which is
/// which.
pub fn skill_list(triggers: &Value, skills: &[Skill]) -> Vec<Value> {
    let mut list: Vec<Value> = skills
        .iter()
        .map(|skill| json!({ "name": skill.name, "description": skill.description }))
        .chain(
            triggers
                .get("distractors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|distractor| {
                    json!({
                        "name": distractor.get("name").cloned().unwrap_or(Value::Null),
                        "description": distractor.get("description").cloned().unwrap_or(Value::Null),
                    })
                }),
        )
        .collect();
    list.sort_by(|a, b| shown(&a["name"]).cmp(&shown(&b["name"])));
    list
}

pub fn description_hash(list: &[Value]) -> String {
    let text = serde_json::to_string(list).unwrap_or_default();
    sha256_hex(text.as_bytes())[..12].to_owned()
}

fn ask_text(count: usize, skills: usize, ids: &[String]) -> String {
    let first = ids.first().cloned().unwrap_or_else(|| "p-001".to_owned());
    let second = ids.get(1).cloned().unwrap_or_else(|| "p-002".to_owned());
    format!(
        "# Pick the skill\n\nskills.json lists {skills} skills, each with a name and a description. prompts.json lists {count} messages that people sent to a coding agent.\n\nFor each message, pick the one skill the agent should load to handle it, or \"none\" when no listed skill fits. Judge from the names and descriptions only.\nDo not open any other file on this machine, and do not look for the answers. Answer each message by itself, as if you had not seen the others.\n\nWrite answers.json next to this file, one key per message id, the value a skill name from skills.json or \"none\":\n\n{{ \"{first}\": \"some-skill\", \"{second}\": \"none\" }}\n\nReply when it is written.\n"
    )
}

pub struct Staged {
    pub prompts: usize,
    pub skills: usize,
    pub hash: String,
}

fn pretty(value: &Value) -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(value).unwrap_or_default()
    )
}

/// Writes what a model needs to answer and nothing it could answer from.
pub fn stage(
    out_dir: &Path,
    set: &str,
    file: Option<&Path>,
    skills: &[Skill],
) -> Result<Staged, Fail> {
    let triggers = load_triggers(file, skills)?;
    let prompts = select_prompts(&triggers, set)?;
    let list = skill_list(&triggers, skills);
    if out_dir.exists() && !out_dir.is_dir() {
        return Err(Fail::new(format!(
            "{} is a file, not a folder. Name a folder to stage into.",
            out_dir.display()
        )));
    }
    fs::create_dir_all(out_dir)?;
    let messages: Vec<Value> = prompts
        .iter()
        .map(|prompt| {
            json!({
                "id": prompt.get("id").cloned().unwrap_or(Value::Null),
                "text": prompt.get("text").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    fs::write(
        out_dir.join("prompts.json"),
        pretty(&Value::Array(messages)),
    )?;
    fs::write(
        out_dir.join("skills.json"),
        pretty(&Value::Array(list.clone())),
    )?;
    let ids: Vec<String> = prompts
        .iter()
        .map(|prompt| shown(prompt.get("id").unwrap_or(&Value::Null)))
        .collect();
    fs::write(
        out_dir.join("ask.md"),
        ask_text(prompts.len(), list.len(), &ids),
    )?;
    Ok(Staged {
        prompts: prompts.len(),
        skills: list.len(),
        hash: description_hash(&list),
    })
}

#[derive(Default, Clone)]
struct Class {
    expected: u64,
    answered: u64,
    tp: u64,
    fp: u64,
    fn_: u64,
}

fn ratio(top: u64, bottom: u64) -> Option<f64> {
    (bottom != 0).then(|| top as f64 / bottom as f64)
}

fn class_value(class: &Class) -> Value {
    json!({
        "expected": class.expected,
        "answered": class.answered,
        "tp": class.tp,
        "fp": class.fp,
        "fn": class.fn_,
        "precision": ratio(class.tp, class.tp + class.fp).map(super::words::js_number),
        "recall": ratio(class.tp, class.tp + class.fn_).map(super::words::js_number),
    })
}

pub fn score_routing(
    triggers: &Value,
    answers: &Value,
    set: &str,
    skills: &[Skill],
) -> Result<Value, Fail> {
    let prompts = select_prompts(triggers, set)?;
    let list = skill_list(triggers, skills);
    let mut listed: BTreeSet<String> = list.iter().map(|skill| shown(&skill["name"])).collect();
    listed.insert(NONE.to_owned());
    let mut table: BTreeMap<String, Class> = BTreeMap::new();
    let mut wrong = Vec::new();
    let mut unlisted = Vec::new();
    let mut correct = 0u64;
    let mut unanswered = 0u64;
    for prompt in &prompts {
        let id = shown(prompt.get("id").unwrap_or(&Value::Null));
        let expected = match prompt.get("expect") {
            Some(Value::String(value)) => value.clone(),
            _ => NONE.to_owned(),
        };
        let given = answers.get(id.as_str());
        if let Some(value) = given
            && !value.is_null()
            && !value.is_string()
        {
            return Err(Fail::new(format!(
                "The answer for {id} must be a skill name or \"none\" as a string. Got {}.",
                serde_json::to_string(value).unwrap_or_default()
            )));
        }
        let answered = given
            .filter(|value| !value.is_null())
            .and_then(Value::as_str)
            .map(|text| text.trim().to_owned());
        table.entry(expected.clone()).or_default().expected += 1;
        if answered.is_none() {
            unanswered += 1;
        }
        if let Some(answer) = &answered
            && listed.contains(answer)
        {
            table.entry(answer.clone()).or_default().answered += 1;
        }
        if answered.as_deref() == Some(expected.as_str()) {
            correct += 1;
            table.entry(expected).or_default().tp += 1;
            continue;
        }
        table.entry(expected.clone()).or_default().fn_ += 1;
        if let Some(answer) = &answered
            && !listed.contains(answer)
        {
            unlisted.push(json!({ "id": id, "answered": answer }));
        }
        if let Some(answer) = &answered
            && listed.contains(answer)
        {
            table.entry(answer.clone()).or_default().fp += 1;
        }
        let mut entry = Map::new();
        entry.insert("id".to_owned(), json!(id));
        entry.insert(
            "text".to_owned(),
            prompt.get("text").cloned().unwrap_or(Value::Null),
        );
        entry.insert("expected".to_owned(), json!(expected));
        entry.insert(
            "answered".to_owned(),
            answered.clone().map_or(Value::Null, Value::String),
        );
        if let Some(near) = prompt.get("near").filter(|near| !near.is_null()) {
            entry.insert("near".to_owned(), near.clone());
        }
        wrong.push(Value::Object(entry));
    }
    let mut classes = Map::new();
    for (name, class) in &table {
        classes.insert(name.clone(), class_value(class));
    }
    let ids: BTreeSet<String> = prompts
        .iter()
        .map(|prompt| shown(prompt.get("id").unwrap_or(&Value::Null)))
        .collect();
    let unmatched: Vec<String> = answers
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, _)| id.clone())
        .filter(|id| !ids.contains(id))
        .collect();
    Ok(json!({
        "set": set,
        "prompts": prompts.len(),
        "correct": correct,
        "accuracy": ratio(correct, prompts.len() as u64).map(super::words::js_number),
        "unanswered": unanswered,
        "descriptions": description_hash(&list),
        "classes": classes,
        "wrong": wrong,
        "unlisted": unlisted,
        "unmatched": unmatched,
    }))
}

pub struct FreezeOptions<'a> {
    pub set: &'a str,
    pub answerer: Option<&'a str>,
    pub triggers: &'a Value,
    pub answers: &'a Value,
    pub skills: &'a [Skill],
}

/// A scored run kept as one file, so a number in a report can be worked out
/// again by anyone.
pub fn freeze_run(options: FreezeOptions<'_>) -> Result<Value, Fail> {
    let prompts = select_prompts(options.triggers, options.set)?;
    let list = skill_list(options.triggers, options.skills);
    let mut saved_prompts = Vec::new();
    for prompt in &prompts {
        let mut entry = Map::new();
        entry.insert(
            "id".to_owned(),
            prompt.get("id").cloned().unwrap_or(Value::Null),
        );
        entry.insert(
            "text".to_owned(),
            prompt.get("text").cloned().unwrap_or(Value::Null),
        );
        entry.insert(
            "expect".to_owned(),
            prompt.get("expect").cloned().unwrap_or(Value::Null),
        );
        if let Some(near) = prompt.get("near").filter(|near| !near.is_null()) {
            entry.insert("near".to_owned(), near.clone());
        }
        saved_prompts.push(Value::Object(entry));
    }
    let mut scored = Map::new();
    for prompt in &prompts {
        let id = shown(prompt.get("id").unwrap_or(&Value::Null));
        if let Some(answer) = options.answers.get(id.as_str()) {
            scored.insert(id, answer.clone());
        }
    }
    Ok(json!({
        "version": 1,
        "set": options.set,
        "answerer": options.answerer,
        "descriptions": description_hash(&list),
        "savedAt": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "skills": list,
        "prompts": saved_prompts,
        "answers": scored,
    }))
}

pub fn replay_run(bundle: &Value, where_: &str) -> Result<Value, Fail> {
    let shape = bundle.get("version").and_then(Value::as_u64) != Some(1)
        || !SETS.contains(&bundle.get("set").and_then(Value::as_str).unwrap_or(""))
        || !bundle.get("skills").is_some_and(Value::is_array)
        || !bundle.get("prompts").is_some_and(Value::is_array)
        || !bundle.get("answers").is_some_and(Value::is_object);
    if shape {
        return Err(Fail::new(format!(
            "{where_} is not a saved routing run (version 1 with set, skills, prompts and answers)."
        )));
    }
    for prompt in bundle
        .get("prompts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let good = prompt.get("id").is_some_and(Value::is_string)
            && prompt.get("text").is_some_and(Value::is_string)
            && prompt
                .get("expect")
                .is_some_and(|value| value.is_null() || value.is_string());
        if !good {
            return Err(Fail::new(format!(
                "{where_} holds a message without an id, a text or an expected skill: {}.",
                serde_json::to_string(prompt).unwrap_or_default()
            )));
        }
    }
    let set = bundle.get("set").and_then(Value::as_str).unwrap_or("tune");
    let prompts: Vec<Value> = bundle
        .get("prompts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|prompt| {
            let mut entry = prompt.as_object().cloned().unwrap_or_default();
            entry.insert("set".to_owned(), json!(set));
            Value::Object(entry)
        })
        .collect();
    let triggers = json!({ "prompts": prompts, "distractors": [] });
    let skills: Vec<Skill> = bundle
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|skill| Skill {
            name: shown(&skill["name"]),
            description: shown(&skill["description"]),
        })
        .collect();
    score_routing(
        &triggers,
        bundle.get("answers").unwrap_or(&Value::Null),
        set,
        &skills,
    )
}

/// Every look at the holdout is written down, so the report can say which one
/// it is.
pub fn record_holdout_look(global: &Path, result: &Value) -> Result<usize, Fail> {
    let file = global.join("evals/holdout-looks.tsv");
    let before = fs::read(&file)
        .map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| !line.is_empty())
                .count()
        })
        .unwrap_or(0);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let line = format!(
        "{}\t{}\t{}\t{}\n",
        Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        shown(result.get("descriptions").unwrap_or(&Value::Null)),
        result.get("prompts").and_then(Value::as_u64).unwrap_or(0),
        result.get("correct").and_then(Value::as_u64).unwrap_or(0)
    );
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    file.write_all(line.as_bytes())?;
    Ok(before + 1)
}

fn show(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| to_fixed(value, 3))
}

fn near_words(wrong: &Value) -> String {
    match wrong.get("near").and_then(Value::as_str) {
        None => String::new(),
        Some(near) if Some(near) == wrong.get("answered").and_then(Value::as_str) => {
            ", the near-miss this message was written to test".to_owned()
        }
        Some(near) => format!(", written to be confused with {near}"),
    }
}

pub fn routing_report(result: &Value, look: Option<usize>, all: bool) -> String {
    let set = shown(result.get("set").unwrap_or(&Value::Null));
    let correct = result.get("correct").and_then(Value::as_u64).unwrap_or(0);
    let prompts = result.get("prompts").and_then(Value::as_u64).unwrap_or(0);
    let unanswered = result
        .get("unanswered")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut lines = vec![format!(
        "Routing, {set} set. {correct} of {prompts} right, accuracy {}{}. Descriptions {} (a hash of the descriptions scored).",
        show(result.get("accuracy").and_then(Value::as_f64)),
        if unanswered > 0 {
            format!(", {unanswered} unanswered")
        } else {
            String::new()
        },
        shown(result.get("descriptions").unwrap_or(&Value::Null))
    )];
    if let Some(look) = look {
        lines.push(if look == 1 {
            "This is the first look at the holdout.".to_owned()
        } else {
            format!("This is look {look} at the holdout. It is spent, and a number from it is a tuned number.")
        });
    }
    let unmatched = array(result.get("unmatched"));
    if !unmatched.is_empty() && unanswered > 0 {
        let shown_ids = unmatched
            .iter()
            .take(3)
            .map(|id| format!("\"{}\"", shown(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let more = if unmatched.len() > 3 { ", ..." } else { "" };
        lines.push(String::new());
        lines.push(wrap(
            &format!(
                "{} in the answers {} no message in the {set} set ({shown_ids}{more}). Check that the answers are keyed by the ids in prompts.json.",
                plural(unmatched.len(), "id"),
                if unmatched.len() == 1 { "matches" } else { "match" }
            ),
            100,
            "",
        ));
    }
    let unlisted = array(result.get("unlisted"));
    if !unlisted.is_empty() {
        let shown_list = unlisted
            .iter()
            .take(5)
            .map(|entry| {
                format!(
                    "{} \"{}\"",
                    shown(entry.get("id").unwrap_or(&Value::Null)),
                    shown(entry.get("answered").unwrap_or(&Value::Null))
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let more = if unlisted.len() > 5 {
            format!(", and {} more", unlisted.len() - 5)
        } else {
            String::new()
        };
        lines.push(String::new());
        lines.push(wrap(
            &format!(
                "{} named no skill in the list and scored as a miss, so a typo reads as a wrong pick: {shown_list}{more}.",
                plural(unlisted.len(), "answer")
            ),
            100,
            "",
        ));
    }
    let wrong = array(result.get("wrong"));
    let answered: Vec<&Value> = wrong
        .iter()
        .filter(|wrong| wrong.get("answered").is_some_and(|value| !value.is_null()))
        .collect();
    let silent = wrong.len() - answered.len();
    let shown_wrong: Vec<&Value> = if all {
        wrong.iter().collect()
    } else {
        answered.iter().take(WRONG_SHOWN).copied().collect()
    };
    if !shown_wrong.is_empty() {
        lines.push(String::new());
        lines.push("Wrong answers".to_owned());
        for wrong in &shown_wrong {
            lines.push(format!(
                "{}  {}\n    needed {}, answered {}{}",
                shown(wrong.get("id").unwrap_or(&Value::Null)),
                wrap(
                    &format!("\"{}\"", shown(wrong.get("text").unwrap_or(&Value::Null))),
                    96,
                    "    "
                ),
                shown(wrong.get("expected").unwrap_or(&Value::Null)),
                wrong
                    .get("answered")
                    .filter(|value| !value.is_null())
                    .map(shown)
                    .unwrap_or_else(|| "nothing".to_owned()),
                near_words(wrong)
            ));
        }
    }
    if !all && answered.len() > shown_wrong.len() {
        lines.push(format!(
            "  and {} more wrong answers. --all lists every one, and --json carries them.",
            answered.len() - shown_wrong.len()
        ));
    }
    if !all && silent > 0 {
        lines.push(format!(
            "  {} {} no answer. --all lists {}.",
            plural(silent, "message"),
            if silent == 1 { "has" } else { "have" },
            if silent == 1 { "it" } else { "them" }
        ));
    }
    lines.push(String::new());
    lines.push(wrap(
        "Per skill. expected: messages that needed it. answered: times it was picked. precision: of the picks, the share that were right. recall: of the messages that needed it, the share it got. A dash means it was never picked.",
        96,
        "",
    ));
    lines.push(String::new());
    lines.push(format!(
        "{:<18}{:>9}{:>9}{:>11}{:>9}",
        "class", "expected", "answered", "precision", "recall"
    ));
    if let Some(classes) = result.get("classes").and_then(Value::as_object) {
        for (name, class) in classes {
            lines.push(format!(
                "{:<18}{:>9}{:>9}{:>11}{:>9}",
                name,
                class.get("expected").and_then(Value::as_u64).unwrap_or(0),
                class.get("answered").and_then(Value::as_u64).unwrap_or(0),
                show(class.get("precision").and_then(Value::as_f64)),
                show(class.get("recall").and_then(Value::as_f64))
            ));
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_skill_has_a_description_and_a_name_that_is_the_folder() {
        let skills = installed_skills();
        assert!(skills.iter().any(|skill| skill.name == "100x"));
        assert!(skills.iter().all(|skill| !skill.description.is_empty()));
    }

    #[test]
    fn a_wrong_answer_that_names_no_listed_skill_scores_as_a_miss() {
        let skills = vec![Skill {
            name: "100x".to_owned(),
            description: "d".to_owned(),
        }];
        let triggers = json!({
            "distractors": [],
            "prompts": [
                {"id": "p1", "set": "tune", "text": "make it", "expect": "100x"},
                {"id": "p2", "set": "tune", "text": "rename it", "expect": null}
            ]
        });
        let result = score_routing(
            &triggers,
            &json!({"p1": "100xx", "p2": "none"}),
            "tune",
            &skills,
        )
        .expect("score");
        assert_eq!(result["correct"], 1);
        assert_eq!(result["unlisted"].as_array().map(Vec::len), Some(1));
        assert_eq!(result["wrong"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn a_prompt_without_a_set_and_a_null_near_fail_as_upstream_does() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("triggers.json");
        let skills = vec![Skill {
            name: "100x".to_owned(),
            description: "d".to_owned(),
        }];
        fs::write(
            &file,
            json!({
                "distractors": [],
                "prompts": [{"id": "p1", "text": "make it", "expect": null}]
            })
            .to_string(),
        )
        .expect("write");
        let error = load_triggers(Some(&file), &skills).expect_err("no set");
        assert!(
            error
                .message
                .contains("p1: set is \"undefined\", it must be tune or holdout."),
            "{}",
            error.message
        );

        fs::write(
            &file,
            json!({
                "distractors": [],
                "prompts": [{"id": "p1", "set": "tune", "text": "make it", "expect": null, "near": null}]
            })
            .to_string(),
        )
        .expect("write");
        let error = load_triggers(Some(&file), &skills).expect_err("null near");
        assert!(
            error
                .message
                .contains("p1: near \"null\" is not a skill in skills/."),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_holdout_look_is_appended_and_keeps_the_earlier_bytes() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("evals/holdout-looks.tsv");
        fs::create_dir_all(file.parent().expect("parent")).expect("dirs");
        fs::write(&file, b"\xff\xfe\n").expect("write");

        let look = record_holdout_look(
            dir.path(),
            &json!({"descriptions": "abc123", "prompts": 2, "correct": 1}),
        )
        .expect("record");

        assert_eq!(look, 2);
        let bytes = fs::read(&file).expect("read");
        assert!(bytes.starts_with(b"\xff\xfe\n"), "earlier bytes were lost");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("\tabc123\t2\t1\n"),
            "the new look is not appended: {text}"
        );
    }
}
