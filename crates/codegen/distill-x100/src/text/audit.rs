// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text audit`: inconsistent capitalization, punctuation and wording
//! (upstream `lib/audit.mjs` and `runAudit`).

use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use super::facts::placeholders_of;
use super::markdown::{clean_inline, visible_text};
use super::profiles::infer_profile;
use super::report::counted;
use super::strings_cmd::{list_strings, markup_document, strings_format};
use crate::{CmdResult, Ctx, Fail, args};

const SMALL_WORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "from", "if", "in", "into", "nor", "of",
    "on", "onto", "or", "per", "the", "to", "up", "via", "vs", "with",
];
const UNITS: &[&str] = &[
    "kg", "g", "mg", "lb", "lbs", "oz", "km", "m", "cm", "mm", "mi", "ft", "in", "s", "ms", "min",
    "h", "hr", "kb", "mb", "gb", "tb", "px", "pt", "fps", "hz", "xp", "hp", "mp",
];
const EXAMPLE_LIMIT: usize = 5;
const FORMAT_NAMES: &[&str] = &["auto", "prose", "lines", "json", "kv", "csv", "xml"];

const FAMILIES: &[(&str, &[&str])] = &[
    ("leave the app", &["quit", "exit", "leave"]),
    (
        "settings",
        &["settings", "options", "preferences", "configuration"],
    ),
    ("remove", &["delete", "remove", "erase", "discard"]),
    ("dismiss", &["cancel", "dismiss", "abort", "never mind"]),
    ("confirm", &["ok", "okay", "confirm", "accept", "got it"]),
    ("go back", &["back", "return", "previous"]),
    ("go on", &["next", "continue", "proceed"]),
    ("try again", &["retry", "try again", "reload"]),
    ("sign in", &["log in", "login", "sign in", "log on"]),
    ("sign out", &["log out", "logout", "sign out"]),
    ("person", &["player", "user", "gamer"]),
    ("input verb", &["click", "tap", "press", "hit"]),
    ("email", &["email", "e-mail"]),
    ("turn on", &["enable", "turn on", "activate", "switch on"]),
    (
        "turn off",
        &["disable", "turn off", "deactivate", "switch off"],
    ),
    (
        "user name",
        &["username", "user name", "nickname", "display name"],
    ),
    (
        "problem",
        &[
            "error",
            "failed",
            "problem",
            "oops",
            "whoops",
            "uh-oh",
            "something went wrong",
        ],
    ),
];

#[derive(Clone, Serialize)]
struct Example {
    key: String,
    value: String,
}

#[derive(Clone, Serialize)]
struct Finding {
    id: &'static str,
    title: String,
    advice: String,
    examples: Vec<Example>,
}

#[derive(Serialize)]
struct Labels {
    count: usize,
    capitalization: Map<String, Value>,
    endings: Map<String, Value>,
}

#[derive(Serialize)]
struct Messages {
    count: usize,
    endings: Map<String, Value>,
}

#[derive(Serialize)]
struct VoiceCounts {
    you: usize,
    we: usize,
}

#[derive(Serialize)]
struct Report {
    strings: usize,
    prose: bool,
    findings: Vec<Finding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    labels: Option<Labels>,
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<Messages>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<VoiceCounts>,
}

struct Prepared {
    key: String,
    value: String,
    text: String,
    words: Vec<String>,
    label: bool,
}

fn mask_for_audit(value: &str) -> String {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            (
                r"(?:^|[^\p{L}\p{N}_])__[A-Za-z0-9][A-Za-z0-9_-]*(?:__[A-Za-z0-9_-]+)*__(?:$|[^\p{L}\p{N}_])",
                " ",
            ),
            (r"%[A-Za-z_][A-Za-z0-9_]*%", "X"),
            (r"%(?-u:\d){1,2}(?:![^!\s]+!)?", "X"),
            (r"\$[A-Z][A-Z0-9_]*\$", "X"),
            (r"\\[VNPvnp]\[(?-u:\d)+\]", "X"),
            (r"\\[Gg](?:[^A-Za-z]|$)", "X"),
            (r"\$t\([^()\n]*\)", "X"),
            (r"%\([A-Za-z_][A-Za-z0-9_.]*\)[-+0#]*(?-u:\d)*(?:\.(?-u:\d)+)?[sdifuxXeEgGcr]", "X"),
            (r"%<[A-Za-z_][A-Za-z0-9_.]*>[-+0#]*(?-u:\d)*(?:\.(?-u:\d)+)?[sdifuxXeEgGcpn]", "X"),
            (r"%\{[A-Za-z_][A-Za-z0-9_.]*\}", "X"),
            (r"\$\{[^{}]*\}", "X"),
            (r"<%=?[^%>]*%>", "X"),
            (r"\[\[[^\[\]]+\]\]", "X"),
            (r"%[-+0#]*(?-u:\d)*(?:\.(?-u:\d)+)?(?:[sdifuxXeEgGcpn@]|(?:hh|h|ll|l|L|q|j|z|t)[sdifuxXeEgGcpn])", "X"),
            (r"§[0-9A-Za-z!]", ""),
            (r"\|c[0-9A-Fa-f]{8}", ""),
            (r"\|[rnh](?:[^a-z]|$)", ""),
            (r"\|H[^|\n]*\|h", ""),
            (r"\|T[^|\n]*\|t", ""),
            (r"\\[CIci]\[(?-u:\d)+\]", ""),
            (r"\\[.|!^<>{}$]", ""),
            (r"</?[A-Za-z][^<>]*>", ""),
            (r"(?i)\[/?(?:b|i|u|color[^\[\]]*)\]", ""),
        ]
        .iter()
        .map(|(pattern, replacement)| (Regex::new(pattern).unwrap(), *replacement))
        .collect()
    });
    let mut text = visible_text(value, "X", false);
    for (pattern, replacement) in patterns {
        text = pattern.replace_all(&text, *replacement).into_owned();
    }
    text
}

fn prepare(key: &str, value: &str) -> Prepared {
    static COLOR: OnceLock<Regex> = OnceLock::new();
    static SPACE: OnceLock<Regex> = OnceLock::new();
    static SENTENCE_END: OnceLock<Regex> = OnceLock::new();
    let color = COLOR.get_or_init(|| {
        Regex::new(r"\[(?:\/?[a-z][A-Za-z0-9_-]*(?:[= ][^\]\n]*)?|#[0-9A-Fa-f]{3,8})?\]").unwrap()
    });
    let space = SPACE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let text = clean_inline(&mask_for_audit(value));
    let text = color.replace_all(&text, "");
    let text = space.replace_all(&text, " ").trim().to_owned();
    let words: Vec<String> = text
        .split(' ')
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let label = words.len() <= 1
        || (words.len() <= 4
            && !text.ends_with(['.', '?', '!'])
            && !SENTENCE_END
                .get_or_init(|| Regex::new(r"[.!?]\s+\S").unwrap())
                .is_match(&text));
    Prepared {
        key: key.to_owned(),
        value: value.to_owned(),
        text,
        words,
        label,
    }
}

fn letters(text: &str) -> String {
    text.chars().filter(|c| c.is_alphabetic()).collect()
}

fn starts_lower(word: &str) -> bool {
    word.chars().next().is_some_and(char::is_lowercase)
}

fn trim_unit(word: &str) -> String {
    let trimmed = word.to_lowercase();
    let mut end = trimmed.len();
    for (index, ch) in trimmed.char_indices().rev() {
        if ch.is_alphanumeric() || ch == '_' {
            break;
        }
        end = index;
    }
    if end > 0 && end < trimmed.len() {
        trimmed[..end].to_owned()
    } else {
        trimmed
    }
}

fn all_x_word_digit(word: &str) -> bool {
    word.chars()
        .all(|c| c == 'X' || c.is_ascii_digit() || c == '_' || !c.is_ascii_alphanumeric())
}

fn acronym_shape(word: &str) -> bool {
    static SHAPE: OnceLock<Regex> = OnceLock::new();
    SHAPE
        .get_or_init(|| Regex::new(r"^[A-Z0-9]{2,}[^A-Za-z0-9_]*$").unwrap())
        .is_match(word)
}

fn capitalization(words: &[String]) -> Option<&'static str> {
    static PAREN: OnceLock<Regex> = OnceLock::new();
    let joined = words.join(" ");
    let paren = PAREN.get_or_init(|| Regex::new(r"\([^)]*\)").unwrap());
    let outside = paren.replace_all(&joined, " ");
    let list: Vec<String> = {
        let split: Vec<String> = outside.split_whitespace().map(str::to_owned).collect();
        if split.is_empty() {
            words.to_vec()
        } else {
            split
        }
    };
    let all_letters = letters(&list.join(" "));
    if all_letters.is_empty() {
        return None;
    }
    if list.first().is_some_and(|word| starts_lower(word)) {
        return Some("lowercase");
    }
    if all_letters.chars().count() >= 2
        && all_letters == all_letters.to_uppercase()
        && list.join(" ").chars().count() > 3
    {
        return Some("uppercase");
    }
    if list.len() == 1 {
        return Some("single");
    }
    let rest: Vec<&String> = list[1..]
        .iter()
        .filter(|word| {
            letters(word).chars().count() > 0
                && !all_x_word_digit(word)
                && !SMALL_WORDS.contains(&word.to_lowercase().as_str())
                && !UNITS.contains(&trim_unit(word).as_str())
                && !acronym_shape(word)
        })
        .collect();
    if rest.is_empty() {
        return Some("single");
    }
    let capitals = rest
        .iter()
        .filter(|word| word.chars().next().is_some_and(char::is_uppercase))
        .count();
    if capitals == 0 {
        return Some("sentence");
    }
    if capitals == rest.len() {
        Some("title")
    } else {
        Some("mixed")
    }
}

fn ending(text: &str) -> &'static str {
    if text.ends_with('…') || text.ends_with("...") {
        return "ellipsis";
    }
    if text.ends_with('.') {
        return "period";
    }
    if text.ends_with('!') {
        return "exclamation";
    }
    if text.ends_with('?') {
        return "question";
    }
    if text.ends_with(':') {
        return "colon";
    }
    "none"
}

fn counts_to_json(counts: &[(String, usize)]) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, value) in counts {
        map.insert(key.clone(), Value::from(*value));
    }
    map
}

fn show_counts(counts: &Map<String, Value>) -> String {
    let shown: Vec<String> = counts
        .iter()
        .map(|(key, value)| format!("{key} {}", value.as_u64().unwrap_or(0)))
        .collect();
    if shown.is_empty() {
        "none".to_owned()
    } else {
        shown.join(", ")
    }
}

struct Minority {
    majority: String,
    counts: Vec<(String, usize)>,
    members: Vec<usize>,
}

fn minority(
    prepared: &[Prepared],
    items: &[usize],
    classify: impl Fn(&Prepared) -> Option<&'static str>,
) -> Option<Minority> {
    let mut found: Vec<(String, Vec<usize>)> = Vec::new();
    for index in items {
        let Some(kind) = classify(&prepared[*index]) else {
            continue;
        };
        if let Some(group) = found.iter_mut().find(|(key, _)| key == kind) {
            group.1.push(*index);
        } else {
            found.push((kind.to_owned(), vec![*index]));
        }
    }
    if found.len() < 2 {
        return None;
    }
    found.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    let majority = found[0].0.clone();
    let counts = found
        .iter()
        .map(|(kind, list)| (kind.clone(), list.len()))
        .collect();
    let members = found
        .iter()
        .skip(1)
        .flat_map(|(_, list)| list.clone())
        .collect();
    Some(Minority {
        majority,
        counts,
        members,
    })
}

fn sample(prepared: &[Prepared], items: &[usize]) -> Vec<Example> {
    items
        .iter()
        .take(EXAMPLE_LIMIT)
        .map(|index| Example {
            key: prepared[*index].key.clone(),
            value: prepared[*index].value.clone(),
        })
        .collect()
}

fn unique_by_key(items: Vec<Example>) -> Vec<Example> {
    let mut out: Vec<Example> = Vec::new();
    for item in items {
        if !out.iter().any(|other| other.key == item.key) {
            out.push(item);
        }
    }
    out
}

fn tally(
    prepared: &[Prepared],
    items: &[usize],
    pick: impl Fn(&Prepared) -> Option<String>,
) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for index in items {
        let Some(value) = pick(&prepared[*index]) else {
            continue;
        };
        if let Some(entry) = counts.iter_mut().find(|(key, _)| *key == value) {
            entry.1 += 1;
        } else {
            counts.push((value, 1));
        }
    }
    counts
}

fn endings_of(prepared: &[Prepared], items: &[usize]) -> Map<String, Value> {
    counts_to_json(&tally(prepared, items, |entry| {
        Some(ending(&entry.text).to_owned())
    }))
}

fn placeholder_style(token: &str) -> Option<&'static str> {
    if token.starts_with("{{") {
        return Some("double braces {{x}}");
    }
    if token.starts_with("${") {
        return Some("dollar braces ${x}");
    }
    if token.starts_with('{') && token.ends_with('}') {
        let inner = &token[1..token.len() - 1];
        if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
            return Some("numbered {0}");
        }
        return Some("named {x}");
    }
    if token.starts_with("__") {
        return Some("double underscores __x__");
    }
    if token.len() > 2 && token.starts_with('%') && token.ends_with('%') {
        return Some("percent pairs %x%");
    }
    if let Some(rest) = token.strip_prefix('%') {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && digits.len() <= 2 {
            let after = &rest[digits.len()..];
            let body = after
                .strip_prefix('!')
                .and_then(|tail| tail.strip_suffix('!'));
            let whole = after.is_empty()
                || body.is_some_and(|body| !body.is_empty() && !body.contains('!'));
            if whole {
                return Some("numbered %1");
            }
        }
        return Some("printf %s %d");
    }
    if token.len() > 2 && token.starts_with('$') && token.ends_with('$') {
        return Some("dollar pairs $X$");
    }
    if token.starts_with("\\V")
        || token.starts_with("\\N")
        || token.starts_with("\\P")
        || token.starts_with("\\v")
        || token.starts_with("\\n")
        || token.starts_with("\\p")
        || token.starts_with("\\G")
        || token.starts_with("\\g")
    {
        return Some("RPG Maker codes \\V[1]");
    }
    if token.starts_with("$t(") {
        return Some("nesting $t(key)");
    }
    None
}

fn terminology_findings(prepared: &[Prepared]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (name, variants) in FAMILIES {
        let mut used: Vec<(&str, usize, Vec<usize>)> = Vec::new();
        for variant in *variants {
            let escaped = regex::escape(variant).replace(' ', r"\s+");
            let pattern = format!(r"(?i)(?:^|[^\p{{L}}\p{{N}}-]){escaped}(?:$|[^\p{{L}}\p{{N}}-])");
            let re = Regex::new(&pattern).unwrap();
            let hits: Vec<usize> = prepared
                .iter()
                .enumerate()
                .filter(|(_, entry)| re.is_match(&entry.text))
                .map(|(index, _)| index)
                .collect();
            if !hits.is_empty() {
                used.push((variant, hits.len(), hits));
            }
        }
        let union: std::collections::HashSet<usize> =
            used.iter().flat_map(|(_, _, hits)| hits.clone()).collect();
        if used.len() < 2 || union.len() < 2 {
            continue;
        }
        let title = format!(
            "Mixed words for \"{name}\": {}",
            used.iter()
                .map(|(variant, count, _)| format!("{variant} ×{count}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let examples = unique_by_key(
            used.iter()
                .flat_map(|(_, _, hits)| sample(prepared, hits).into_iter().take(2))
                .collect(),
        );
        findings.push(Finding {
            id: "terminology",
            title,
            advice: "Pick one word for this action and use it everywhere. Check that the others are not different concepts.".to_owned(),
            examples,
        });
    }
    findings
}

fn audit_entries(entries: &[(String, String)], prose: bool) -> Report {
    static PLEASE: OnceLock<Regex> = OnceLock::new();
    static WE: OnceLock<Regex> = OnceLock::new();
    static YOU: OnceLock<Regex> = OnceLock::new();
    static LOWER_AUTOCAP: OnceLock<Regex> = OnceLock::new();
    let prepared: Vec<Prepared> = entries
        .iter()
        .map(|(key, value)| prepare(key, value))
        .filter(|entry| !entry.words.is_empty())
        .collect();
    let mut findings: Vec<Finding> = Vec::new();
    let all: Vec<usize> = (0..prepared.len()).collect();
    let labels: Vec<usize> = all
        .iter()
        .copied()
        .filter(|index| prepared[*index].label)
        .collect();
    let messages: Vec<usize> = all
        .iter()
        .copied()
        .filter(|index| !prepared[*index].label)
        .collect();
    let mut report = Report {
        strings: prepared.len(),
        prose,
        findings: Vec::new(),
        labels: None,
        messages: None,
        voice: None,
    };

    if !prose {
        let phrase_case =
            |entry: &Prepared| capitalization(&entry.words).filter(|kind| *kind != "single");
        let phrase_labels: Vec<usize> = labels
            .iter()
            .copied()
            .filter(|index| {
                prepared[*index].words.len() >= 2 || starts_lower(&prepared[*index].words[0])
            })
            .collect();
        let label_case = minority(&prepared, &phrase_labels, phrase_case);
        let label_case_all = counts_to_json(&tally(&prepared, &labels, |entry| {
            capitalization(&entry.words).map(str::to_owned)
        }));
        report.labels = Some(Labels {
            count: labels.len(),
            capitalization: label_case_all,
            endings: endings_of(&prepared, &labels),
        });
        report.messages = Some(Messages {
            count: messages.len(),
            endings: endings_of(&prepared, &messages),
        });

        if let Some(case) = label_case {
            findings.push(Finding {
                id: "label-case",
                title: format!(
                    "Labels mix capitalization: {}",
                    case.counts
                        .iter()
                        .map(|(kind, count)| format!("{kind} ×{count}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                advice: format!(
                    "Unify the labels. {} is the most common style here, so move the others to it unless the product has a written rule.",
                    case.majority
                ),
                examples: sample(&prepared, &case.members),
            });
        }

        let label_end: Vec<usize> = labels
            .iter()
            .copied()
            .filter(|index| matches!(ending(&prepared[*index].text), "none" | "period"))
            .collect();
        if let Some(end) = minority(&prepared, &label_end, |entry| Some(ending(&entry.text))) {
            findings.push(Finding {
                id: "label-punctuation",
                title: format!(
                    "Labels disagree on a final period: {}",
                    end.counts
                        .iter()
                        .map(|(kind, count)| format!("{kind} ×{count}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                advice: "Labels and buttons take no final period.".to_owned(),
                examples: sample(&prepared, &end.members),
            });
        }

        let message_end: Vec<usize> = messages
            .iter()
            .copied()
            .filter(|index| {
                matches!(ending(&prepared[*index].text), "none" | "period")
                    && prepared[*index].words.len() >= 3
            })
            .collect();
        if let Some(end) = minority(&prepared, &message_end, |entry| Some(ending(&entry.text))) {
            findings.push(Finding {
                id: "message-punctuation",
                title: format!(
                    "Messages disagree on a final period: {}",
                    end.counts
                        .iter()
                        .map(|(kind, count)| format!("{kind} ×{count}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                advice: "Pick one rule for full-sentence messages. A period on every full sentence is the safe choice.".to_owned(),
                examples: sample(&prepared, &end.members),
            });
        }

        let lower_starts: Vec<usize> = messages
            .iter()
            .copied()
            .filter(|index| {
                let word = &prepared[*index].words[0];
                starts_lower(word)
                    && !LOWER_AUTOCAP
                        .get_or_init(|| Regex::new(r"^[a-z]+[A-Z]").unwrap())
                        .is_match(word)
            })
            .collect();
        if !lower_starts.is_empty() {
            findings.push(Finding {
                id: "starts-lowercase",
                title: format!(
                    "{} messages start with a lowercase letter",
                    lower_starts.len()
                ),
                advice: "Start sentences with a capital unless it is a deliberate style."
                    .to_owned(),
                examples: sample(&prepared, &lower_starts),
            });
        }

        let shouting: Vec<usize> = messages
            .iter()
            .copied()
            .filter(|index| ending(&prepared[*index].text) == "exclamation")
            .collect();
        if shouting.len() >= 3 && shouting.len() as f64 / messages.len().max(1) as f64 > 0.25 {
            findings.push(Finding {
                id: "exclamations",
                title: format!(
                    "{} of {} messages end in \"!\"",
                    shouting.len(),
                    messages.len()
                ),
                advice:
                    "Keep \"!\" for real celebration. Errors and neutral status never take one."
                        .to_owned(),
                examples: sample(&prepared, &shouting),
            });
        }

        let please = PLEASE.get_or_init(|| Regex::new(r"(?i)(?-u:\b)please(?-u:\b)").unwrap());
        let polite: Vec<usize> = messages
            .iter()
            .copied()
            .filter(|index| please.is_match(&prepared[*index].text))
            .collect();
        if polite.len() >= 3 && polite.len() as f64 / messages.len().max(1) as f64 > 0.2 {
            findings.push(Finding {
                id: "please",
                title: format!(
                    "{} of {} messages contain \"please\"",
                    polite.len(),
                    messages.len()
                ),
                advice:
                    "Use \"please\" only where you ask for a real effort or apologize for a delay."
                        .to_owned(),
                examples: sample(&prepared, &polite),
            });
        }

        let mut overlong: Vec<usize> = all
            .iter()
            .copied()
            .filter(|index| {
                let entry = &prepared[*index];
                (entry.label && entry.text.chars().count() > 30) || entry.text.chars().count() > 160
            })
            .collect();
        overlong.sort_by(|a, b| {
            prepared[*b]
                .text
                .chars()
                .count()
                .cmp(&prepared[*a].text.chars().count())
        });
        if !overlong.is_empty() {
            findings.push(Finding {
                id: "length",
                title: format!(
                    "{} strings are long for their role (label over 30 characters, or message over 160)",
                    overlong.len()
                ),
                advice: "Check the layout. Shorten labels first.".to_owned(),
                examples: sample(&prepared, &overlong),
            });
        }

        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for index in &all {
            let normal: String = prepared[*index]
                .text
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect();
            if normal.is_empty() {
                continue;
            }
            if let Some(group) = groups.iter_mut().find(|(key, _)| *key == normal) {
                group.1.push(*index);
            } else {
                groups.push((normal, vec![*index]));
            }
        }
        let near: Vec<Vec<usize>> = groups
            .into_iter()
            .map(|(_, list)| list)
            .filter(|list| {
                let mut texts: Vec<&str> = list
                    .iter()
                    .map(|index| prepared[*index].text.as_str())
                    .collect();
                texts.sort_unstable();
                texts.dedup();
                texts.len() > 1
            })
            .collect();
        if !near.is_empty() {
            findings.push(Finding {
                id: "near-duplicates",
                title: format!("{} strings appear in several spellings", near.len()),
                advice: "Use one spelling for the same text. Keep the keys: they may mean different places."
                    .to_owned(),
                examples: near
                    .iter()
                    .take(EXAMPLE_LIMIT)
                    .flat_map(|list| sample(&prepared, list).into_iter().take(3))
                    .collect(),
            });
        }
    }

    let dots: Vec<usize> = all
        .iter()
        .copied()
        .filter(|index| prepared[*index].text.contains("..."))
        .collect();
    let chars: Vec<usize> = all
        .iter()
        .copied()
        .filter(|index| prepared[*index].text.contains('…'))
        .collect();
    if !dots.is_empty() && !chars.is_empty() {
        findings.push(Finding {
            id: "ellipsis-style",
            title: format!(
                "Two ellipsis styles: \"...\" ×{}, \"…\" ×{}",
                dots.len(),
                chars.len()
            ),
            advice: "Use one. The single character \"…\" is the typographic choice.".to_owned(),
            examples: sample(
                &prepared,
                if dots.len() <= chars.len() {
                    &dots
                } else {
                    &chars
                },
            ),
        });
    }

    static STRAIGHT: OnceLock<Regex> = OnceLock::new();
    let straight_re = STRAIGHT.get_or_init(|| Regex::new(r"(?-u:\w)'(?-u:\w)").unwrap());
    let straight: Vec<usize> = all
        .iter()
        .copied()
        .filter(|index| straight_re.is_match(&prepared[*index].text))
        .collect();
    let curly: Vec<usize> = all
        .iter()
        .copied()
        .filter(|index| {
            let text = &prepared[*index].text;
            let chars: Vec<char> = text.chars().collect();
            chars.windows(3).any(|window| {
                window[0].is_alphanumeric() && window[1] == '’' && window[2].is_alphanumeric()
            })
        })
        .collect();
    if !straight.is_empty() && !curly.is_empty() {
        findings.push(Finding {
            id: "apostrophe-style",
            title: format!(
                "Two apostrophe styles: straight ×{}, curly ×{}",
                straight.len(),
                curly.len()
            ),
            advice: "Use one style everywhere.".to_owned(),
            examples: sample(
                &prepared,
                if straight.len() <= curly.len() {
                    &straight
                } else {
                    &curly
                },
            ),
        });
    }

    let mut styles: Vec<(&'static str, Vec<usize>)> = Vec::new();
    for index in &all {
        for token in placeholders_of(&prepared[*index].value, true) {
            let Some(style) = placeholder_style(&token) else {
                continue;
            };
            if let Some((_, list)) = styles.iter_mut().find(|(key, _)| *key == style) {
                list.push(*index);
            } else {
                styles.push((style, vec![*index]));
            }
        }
    }
    if styles.len() > 1 {
        styles.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
        findings.push(Finding {
            id: "placeholder-style",
            title: format!(
                "Mixed placeholder styles: {}",
                styles
                    .iter()
                    .map(|(style, list)| format!("{style} ×{}", list.len()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            advice: "This may be a code constraint. Report it. Do not change placeholders."
                .to_owned(),
            examples: unique_by_key(
                styles
                    .iter()
                    .skip(1)
                    .flat_map(|(_, list)| sample(&prepared, list))
                    .collect(),
            ),
        });
    }

    findings.extend(terminology_findings(&prepared));

    if !prose {
        let we = WE
            .get_or_init(|| Regex::new(r"(?i)(?-u:\b)(?:we|our|us|we're|we've)(?-u:\b)").unwrap());
        let you = YOU
            .get_or_init(|| Regex::new(r"(?i)(?-u:\b)(?:you|your|you're|you've)(?-u:\b)").unwrap());
        let we_count = prepared
            .iter()
            .filter(|entry| we.is_match(&entry.text))
            .count();
        let you_count = prepared
            .iter()
            .filter(|entry| you.is_match(&entry.text))
            .count();
        report.voice = Some(VoiceCounts {
            you: you_count,
            we: we_count,
        });
        if we_count >= 3 && you_count >= 3 {
            static MIXED: OnceLock<Regex> = OnceLock::new();
            let mixed_re = MIXED
                .get_or_init(|| Regex::new(r"(?i)(?-u:\b)we(?-u:\b)|(?-u:\b)our(?-u:\b)").unwrap());
            let mixed: Vec<usize> = all
                .iter()
                .copied()
                .filter(|index| mixed_re.is_match(&prepared[*index].text))
                .collect();
            findings.push(Finding {
                id: "voice",
                title: format!(
                    "Voice mixes \"we\" ({we_count} strings) and \"you\" ({you_count} strings)"
                ),
                advice: "Choose who speaks. Product voice is usually \"you\" for the reader and no \"we\" except for support contact lines.".to_owned(),
                examples: sample(&prepared, &mixed),
            });
        }
    }

    report.findings = findings;
    report
}

fn format_audit(report: &Report, file: &str) -> String {
    let head = if report.prose {
        format!("{}, read as prose", counted(report.strings, "paragraph"))
    } else {
        counted(report.strings, "string")
    };
    let mut lines = vec![format!("{file}  {head}")];
    if report.strings == 0 {
        lines.push("  Nothing to audit: the input has no strings.".to_owned());
        return lines.join("\n");
    }
    if let Some(labels) = &report.labels {
        if labels.count > 0 {
            lines.push(format!(
                "  labels ({}): case {}; endings {}",
                labels.count,
                show_counts(&labels.capitalization),
                show_counts(&labels.endings)
            ));
        }
        if let Some(messages) = &report.messages
            && messages.count > 0
        {
            lines.push(format!(
                "  messages ({}): endings {}",
                messages.count,
                show_counts(&messages.endings)
            ));
        }
    }
    if report.findings.is_empty() {
        lines.push(
            if report.prose {
                "  No wording problems found. Text read as prose is checked for terms only: capitalization, endings and voice need a file of strings."
            } else {
                "  No consistency problems found."
            }
            .to_owned(),
        );
    }
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let space = SPACE.get_or_init(|| Regex::new(r"\s+").unwrap());
    for finding in &report.findings {
        lines.push(format!("  - {}", finding.title));
        lines.push(format!("      {}", finding.advice));
        for example in &finding.examples {
            let value = space.replace_all(&example.value, " ").trim().to_owned();
            lines.push(format!("      {}: \"{value}\"", example.key));
        }
    }
    lines.join("\n")
}

const AUDIT_HELP: &str = r#"100x text audit: Find inconsistent capitalization, punctuation and wording.

Usage
  100x text audit <file>

Options
  --format <name>    auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>    csv and tsv: the column to use (default: the English one; a number counts)
  --json             machine-readable output
  -h, --help         show this help

Example
  100x text audit locales/en.json

Reports and exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

fn pick_format(value: Option<&str>) -> Result<String, Fail> {
    let value = value.unwrap_or("auto");
    if !FORMAT_NAMES.contains(&value) {
        return Err(Fail::code(
            2,
            format!(
                "--format must be one of: {} (got \"{value}\")",
                FORMAT_NAMES.join(", ")
            ),
        ));
    }
    Ok(value.to_owned())
}

pub(crate) fn run_audit(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(AUDIT_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[("format", true), ("column", true), ("json", false)];
    let parsed = super::parse_command("audit", argv, OPTIONS)?;
    super::check_stdin_twice("audit", &parsed.positionals)?;
    if parsed.positionals.len() != 1 {
        return Err(Fail::code(2, "audit needs one file"));
    }
    let file = parsed.positionals[0].clone();
    let source = super::read_source(&file)?;
    let mut format = pick_format(parsed.value("format"))?;
    if format == "auto" {
        let structured = strings_format(&file, Some("auto"), &source);
        format = if structured != "lines" {
            structured
        } else if !markup_document(&file) && infer_profile(Some(&file), &source, None) == "ui" {
            "lines".to_owned()
        } else {
            "prose".to_owned()
        };
    }
    let entries: Vec<(String, String)> = if format == "prose" {
        super::markdown::parse_document(&source, false)
            .into_iter()
            .filter(|block| block.is_prose())
            .map(|block| (format!("line {}", block.locate(0)), block.text))
            .collect()
    } else {
        list_strings(
            &source,
            &format,
            parsed.flag("all-strings"),
            parsed.value("column"),
        )
        .map_err(|message| Fail::code(2, format!("{file}: {message}")))?
        .editable
        .into_iter()
        .map(|entry| (entry.key, entry.text))
        .collect()
    };
    let report = audit_entries(&entries, format == "prose");
    if parsed.flag("json") {
        let text =
            serde_json::to_string_pretty(&report).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        ctx.say(format_audit(&report, &file));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn capitalization_treats_non_ascii_letters_as_non_words() {
        let words = ["Open".to_owned(), "Настройки".to_owned()];
        assert_eq!(capitalization(&words), Some("single"));
    }

    #[test]
    fn placeholder_style_requires_the_whole_token_to_be_numbered() {
        assert_eq!(placeholder_style("%1"), Some("numbered %1"));
        assert_eq!(placeholder_style("%12!name!"), Some("numbered %1"));
        assert_eq!(placeholder_style("%1$s"), Some("printf %s %d"));
        assert_eq!(placeholder_style("%02d"), Some("printf %s %d"));
    }

    #[test]
    fn mixed_label_capitalization_is_reported() {
        let report = audit_entries(
            &entries(&[
                ("a", "Save changes"),
                ("b", "Cancel changes"),
                ("c", "press save"),
            ]),
            false,
        );
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.id == "label-case")
        );
    }

    #[test]
    fn terminology_mix_is_reported() {
        let report = audit_entries(
            &entries(&[
                ("a", "Delete the file"),
                ("b", "Remove the file"),
                ("c", "Delete this"),
            ]),
            false,
        );
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.id == "terminology")
        );
    }

    #[test]
    fn prose_reports_terms_only() {
        let report = audit_entries(
            &entries(&[
                ("line 1", "Delete the file."),
                ("line 2", "Remove the file."),
            ]),
            true,
        );
        assert!(report.labels.is_none());
        assert!(report.voice.is_none());
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.id == "terminology")
        );
    }
}
