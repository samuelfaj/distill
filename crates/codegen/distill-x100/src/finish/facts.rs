// Modified for Distill by Samuel Fajreldines, 2026.
//! The words the owner reads first, checked for stock phrases in process
//! (upstream `lib/fact-words.mjs`).

use serde_json::Value;

use crate::runlog::runfile::modern;
use crate::text::{LintOptions, lint_source};

const SHOWN: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub key: String,
    pub name: String,
    pub text: String,
}

fn push_list(run: &Value, key: &str, name: &str, facts: &mut Vec<Fact>) {
    let Some(items) = run.get(key).and_then(Value::as_array) else {
        return;
    };
    for (index, item) in items.iter().enumerate() {
        let text = item.as_str().unwrap_or("");
        facts.push(Fact {
            key: format!("{key}.{index}"),
            name: format!("{name} {}", index + 1),
            text: text.to_owned(),
        });
    }
}

/// The facts the owner reads first, one entry each, blank ones left out.
pub fn fact_lines(run: &Value) -> Vec<Fact> {
    let run = modern(run);
    let mut facts = Vec::new();
    for (key, name) in [
        ("pitch", "the pitch"),
        ("moment", "the moment"),
        ("verdictWhy", "the reason for the verdict"),
    ] {
        facts.push(Fact {
            key: key.to_owned(),
            name: name.to_owned(),
            text: run
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        });
    }
    push_list(&run, "tryFirst", "try-first step", &mut facts);
    push_list(&run, "nextAsks", "next ask", &mut facts);
    for fact in &mut facts {
        fact.text = fact.text.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    facts.retain(|fact| !fact.text.is_empty());
    facts
}

/// A warning for each stock phrase in the facts, or nothing when the words are plain.
pub fn padded_facts(run: &Value) -> Vec<String> {
    let facts = fact_lines(run);
    if facts.is_empty() {
        return Vec::new();
    }
    let source = format!(
        "{}\n",
        facts
            .iter()
            .map(|fact| fact.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    );
    let Ok(report) = lint_source(
        &source,
        &LintOptions {
            profile: Some("message".to_owned()),
            ..Default::default()
        },
    ) else {
        return Vec::new();
    };
    let found: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.kind == "slop")
        .collect();
    if found.is_empty() {
        return Vec::new();
    }
    let hits: Vec<(&Fact, String)> = found
        .iter()
        .filter_map(|finding| {
            let line = finding.line.0 as usize;
            let fact = facts.get(line.saturating_sub(1) / 2)?;
            let said = finding
                .matched
                .clone()
                .filter(|matched: &String| !matched.is_empty())
                .unwrap_or_else(|| finding.rule.clone());
            Some((fact, said))
        })
        .collect();
    if hits.is_empty() {
        return Vec::new();
    }
    let shown: Vec<String> = hits
        .iter()
        .take(SHOWN)
        .map(|(fact, said)| format!("\"{said}\" in {}", fact.name))
        .collect();
    let more = if hits.len() > SHOWN {
        format!(", and {} more", hits.len() - SHOWN)
    } else {
        String::new()
    };
    vec![format!(
        "the words the owner reads first have stock phrases: {}{more}. Say each one plainly, for example `100x run set {} \"<plainer>\"`. `100x text lint <file> --profile message` explains each rule",
        shown.join(", "),
        hits[0].0.key
    )]
}
