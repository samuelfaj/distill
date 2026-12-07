// Modified for Distill by Samuel Fajreldines, 2026.
//! The reference lists: `100x text words`, `rules` and `profiles`
//! (upstream `lib/commands.mjs`).

use serde_json::{Map, Value, json};

use super::model::Num;
use super::profiles::profile;
use super::rules::RULES;
use super::text::js_number;
use super::vocab::{IDIOMS, NOMINALIZATIONS, PLAIN_WORDS, WORDY_PHRASES};
use super::{no_arguments, parse_command};
use crate::{CmdResult, Ctx, Fail};

const WORDS_HELP: &str = r#"100x text words: Print plain-word swaps, wordy phrases and idioms.

Usage
  100x text words

Options
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text words

Exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const RULES_HELP: &str = r#"100x text rules: List every rule with its weight.

Usage
  100x text rules

Options
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text rules --json

Exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const PROFILES_HELP: &str = r#"100x text profiles: List the surface profiles.

Usage
  100x text profiles

Options
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text profiles

Exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const PROFILE_NAMES: &[&str] = &["ui", "docs", "article", "message", "marketing", "narrative"];

fn reference_args(command: &str, argv: &[String]) -> Result<bool, Fail> {
    let parsed = parse_command(command, argv, &[("json", false)])?;
    super::check_stdin_twice(command, &parsed.positionals)?;
    no_arguments(command, &parsed.positionals)?;
    Ok(parsed.flag("json"))
}

pub(crate) fn run_words(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(WORDS_HELP);
        return Ok(0);
    }
    let json = reference_args("words", argv)?;
    if json {
        let plain: Map<String, Value> = PLAIN_WORDS
            .iter()
            .map(|(from, to)| ((*from).to_owned(), json!(*to)))
            .collect();
        let nouns: Map<String, Value> = NOMINALIZATIONS
            .iter()
            .map(|(from, to)| ((*from).to_owned(), json!(*to)))
            .collect();
        let wordy: Vec<Value> = WORDY_PHRASES
            .iter()
            .map(|(from, to)| json!([from, to]))
            .collect();
        let value = json!({
            "plainWords": plain,
            "wordyPhrases": wordy,
            "nominalizations": nouns,
            "idioms": IDIOMS,
        });
        ctx.say(
            serde_json::to_string_pretty(&value).map_err(|error| Fail::new(error.to_string()))?,
        );
        return Ok(0);
    }
    let mut lines = vec!["Plain words (heavy word → plain word)".to_owned()];
    for (from, to) in PLAIN_WORDS {
        lines.push(format!("  {from} → {to}"));
    }
    lines.push(String::new());
    lines.push("Wordy phrases (phrase → shorter form)".to_owned());
    for (from, to) in WORDY_PHRASES {
        lines.push(format!("  {} → {to}", readable(from)));
    }
    lines.push(String::new());
    lines.push("Action buried in a noun (make/take/give/perform + noun → verb)".to_owned());
    for (from, to) in NOMINALIZATIONS {
        lines.push(format!("  a {from} → {to}"));
    }
    lines.push(String::new());
    lines.push("Idioms and business clichés (say the plain thing)".to_owned());
    for idiom in IDIOMS {
        lines.push(format!("  {}", readable(idiom)));
    }
    ctx.say(super::in_our_words(&lines.join("\n")));
    Ok(0)
}

fn readable(pattern: &str) -> String {
    pattern.replace("(?:", "(").replace("[- ]", " ")
}

pub(crate) fn run_rules(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(RULES_HELP);
        return Ok(0);
    }
    let json = reference_args("rules", argv)?;
    if json {
        let rules: Vec<Value> = RULES
            .iter()
            .map(|rule| {
                json!({
                    "id": rule.id,
                    "kind": rule.kind,
                    "weight": Num(rule.weight),
                    "applies": rule.applies,
                    "strict": rule.strict,
                    "title": rule.title,
                })
            })
            .collect();
        ctx.say(
            serde_json::to_string_pretty(&rules).map_err(|error| Fail::new(error.to_string()))?,
        );
        return Ok(0);
    }
    let mut lines = Vec::new();
    for rule in RULES {
        let weight = js_number(rule.weight);
        lines.push(format!(
            "{} {} {} {}{}  {}",
            pad_end(rule.id, 24),
            pad_end(rule.kind, 8),
            pad_end(&weight, 5),
            rule.applies.join(","),
            if rule.strict { " (strict only)" } else { "" },
            rule.title
        ));
    }
    ctx.say(super::in_our_words(&lines.join("\n")));
    Ok(0)
}

pub(crate) fn run_profiles(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(PROFILES_HELP);
        return Ok(0);
    }
    let json = reference_args("profiles", argv)?;
    let rows: Vec<(&str, &str)> = PROFILE_NAMES
        .iter()
        .map(|name| {
            let label = profile(name).map_or("", |config| config.label);
            (*name, label)
        })
        .collect();
    if json {
        let value: Vec<Value> = rows
            .iter()
            .map(|(name, label)| json!({ "name": name, "label": label }))
            .collect();
        ctx.say(
            serde_json::to_string_pretty(&value).map_err(|error| Fail::new(error.to_string()))?,
        );
        return Ok(0);
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|(name, label)| format!("{} {label}", pad_end(name, 10)))
        .collect();
    ctx.say(super::in_our_words(&lines.join("\n")));
    Ok(0)
}

fn pad_end(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - length))
}
