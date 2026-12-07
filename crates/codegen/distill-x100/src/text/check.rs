// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text check`: compare a rewrite with its original (upstream `lib/check.mjs`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use super::changes::{RuleDelta, Sentences, Tells, sentence_changes, tell_changes};
use super::claims::{SentenceReport, compare_sentences};
use super::facts::{
    TextFacts, comments_of, document_looks_english, fact_text, headings_of, images_of,
    inline_code_of, link_pairs_of, links_of, lists_of, looks_english, protected_regions, tables_of,
    text_facts,
};
use super::json_source::{entry_key, looks_translatable, parse_json_strings};
use super::lint::{LintOptions, choose_format, lint_source};
use super::model::{Finding, Report};
use super::moved::moved_facts;
use super::profiles::infer_profile;
use super::report::counted;
use super::structured::{is_entry_format, kv_comments, parse_structured};
use super::text::{is_latin_script, js_number, round};
use super::voice::{Collector, Voice, add_voice, compare_voice};

const WRAPPER_RULES: &[&str] = &["chatbot-residue", "template-leftover"];
const DEFAULT_PROSE_GROWTH: f64 = 1.1;
const DEFAULT_STRING_GROWTH: f64 = 1.15;
const STRING_GROWTH: f64 = 1.3;
const EVEN_BELOW: f64 = 0.3;
const BURSTINESS_MIN_SENTENCES: usize = 10;

#[derive(Serialize, Clone)]
pub(crate) struct Issue {
    pub code: String,
    pub message: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct FactCount {
    pub label: String,
    pub total: usize,
    pub kept: usize,
}

#[derive(Serialize, Clone)]
pub(crate) struct Words {
    pub before: usize,
    pub after: usize,
    pub growth: super::model::Num,
}

#[derive(Serialize, Clone)]
pub(crate) struct ScorePair {
    pub before: super::model::Num,
    pub after: super::model::Num,
    #[serde(rename = "beforeBand")]
    pub before_band: String,
    #[serde(rename = "afterBand")]
    pub after_band: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct BurstPair {
    pub before: super::model::Num,
    pub after: super::model::Num,
    #[serde(rename = "beforeBand")]
    pub before_band: Option<String>,
    #[serde(rename = "afterBand")]
    pub after_band: Option<String>,
}

#[derive(Serialize, Clone)]
pub(crate) struct StringsStats {
    pub total: usize,
    pub changed: usize,
}

#[derive(Serialize, Clone)]
pub(crate) struct StringsChanges {
    pub total: usize,
    pub changed: usize,
    pub shorter: usize,
    pub longer: usize,
}

#[derive(Serialize, Clone)]
pub(crate) struct Changes {
    pub tells: Tells,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sentences: Option<Sentences>,
    pub facts: Vec<FactCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strings: Option<StringsChanges>,
}

#[derive(Serialize, Clone)]
pub(crate) struct Stats {
    pub changes: Changes,
    pub words: Words,
    pub slop: ScorePair,
    pub clarity: ScorePair,
    pub burstiness: BurstPair,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strings: Option<StringsStats>,
}

#[derive(Serialize, Clone)]
pub(crate) struct CheckResult {
    pub ok: bool,
    pub identical: bool,
    pub format: String,
    pub profile: String,
    pub level: String,
    pub english: bool,
    pub errors: Vec<Issue>,
    pub warnings: Vec<Issue>,
    pub stats: Option<Stats>,
}

struct CollectorState {
    errors: Vec<Issue>,
    warnings: Vec<Issue>,
    facts: Vec<FactCount>,
    lengths: (usize, usize),
    voice_before: Voice,
    voice_after: Voice,
}

impl CollectorState {
    fn new() -> Self {
        Self {
            errors: Vec::new(),
            warnings: Vec::new(),
            facts: Vec::new(),
            lengths: (0, 0),
            voice_before: Voice::default(),
            voice_after: Voice::default(),
        }
    }

    fn tally(&mut self, label: &str, total: usize, kept: usize) {
        if total == 0 {
            return;
        }
        match self.facts.iter_mut().find(|fact| fact.label == label) {
            Some(fact) => {
                fact.total += total;
                fact.kept += kept;
            }
            None => self.facts.push(FactCount {
                label: label.to_owned(),
                total,
                kept,
            }),
        }
    }
}

impl Collector for CollectorState {
    fn warn(&mut self, code: &str, message: String) {
        self.warnings.push(Issue {
            code: code.to_owned(),
            message,
        });
    }

    fn error(&mut self, code: &str, message: String) {
        self.errors.push(Issue {
            code: code.to_owned(),
            message,
        });
    }
}

fn regex(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).unwrap())
}

fn show(items: &[String], limit: usize) -> String {
    let shown: Vec<String> = items
        .iter()
        .take(limit)
        .map(|item| {
            if item.chars().count() > 70 {
                format!("\"{}…\"", item.chars().take(67).collect::<String>())
            } else {
                format!("\"{item}\"")
            }
        })
        .collect();
    if items.len() > limit {
        format!("{} (+{} more)", shown.join(", "), items.len() - limit)
    } else {
        shown.join(", ")
    }
}

fn diff_counts(before: &[String], after: &[String]) -> (Vec<String>, Vec<String>) {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for item in before {
        match counts.iter_mut().find(|(key, _)| key == item) {
            Some((_, count)) => *count += 1,
            None => counts.push((item.clone(), 1)),
        }
    }
    let mut added = Vec::new();
    for item in after {
        if let Some((_, count)) = counts.iter_mut().find(|(key, _)| key == item)
            && *count > 0
        {
            *count -= 1;
        } else {
            added.push(item.clone());
        }
    }
    let mut missing = Vec::new();
    for (item, left) in counts {
        for _ in 0..left {
            missing.push(item.clone());
        }
    }
    (missing, added)
}

fn same_stem(x: &str, y: &str) -> bool {
    let x: Vec<char> = x.chars().collect();
    let y: Vec<char> = y.chars().collect();
    let mut shared = 0usize;
    while shared < x.len() && shared < y.len() && x[shared] == y[shared] {
        shared += 1;
    }
    shared >= 3 && shared as f64 >= x.len().min(y.len()) as f64 * 0.6
}

fn diff_negations(before: &[String], after: &[String]) -> (Vec<String>, Vec<String>) {
    let mut unmatched: Vec<String> = after.to_vec();
    let mut missing = Vec::new();
    for word in before {
        if let Some(index) = unmatched
            .iter()
            .position(|other| other == word || same_stem(word, other))
        {
            unmatched.remove(index);
        } else {
            missing.push(word.clone());
        }
    }
    (missing, unmatched)
}

fn token_uses(text: &str, name: &str) -> usize {
    if name.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut at = 0usize;
    while let Some(found) = text[at..].find(name) {
        let start = at + found;
        let left_start = text[..start]
            .char_indices()
            .rev()
            .nth(1)
            .map_or(0, |(index, _)| index);
        let left = &text[left_start..start];
        let right: String = text[start + name.len()..].chars().take(2).collect();
        let left_word = left
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let left_dash = left.ends_with('-')
            && left
                .chars()
                .rev()
                .nth(1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let right_word = right
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let right_dash = right.starts_with('-')
            && right
                .chars()
                .nth(1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if !(left_word || left_dash || right_word || right_dash) {
            count += 1;
        }
        at = start + name.len();
    }
    count
}

fn tokens_of(text: &str) -> HashSet<String> {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    static LEAD: OnceLock<Regex> = OnceLock::new();
    static TRAIL: OnceLock<Regex> = OnceLock::new();
    let split = regex(&SPLIT, r#"[\s"'“”‘’()\[\]<>]+"#);
    let lead = regex(&LEAD, r"^[*:@$#%]+");
    let trail = regex(&TRAIL, r"[*.,;:!?]+$");
    split
        .split(text)
        .map(|token| lead.replace(token, "").into_owned())
        .map(|token| trail.replace(&token, "").into_owned())
        .filter(|token| !token.is_empty())
        .collect()
}

fn looks_altered(name: &str, token: &str) -> bool {
    if token.to_lowercase() == name.to_lowercase() {
        return true;
    }
    let a: Vec<char> = name.chars().collect();
    let b: Vec<char> = token.chars().collect();
    let mut shared = 0usize;
    while shared < a.len() && shared < b.len() && a[shared] == b[shared] {
        shared += 1;
    }
    shared >= 3 && shared as f64 >= a.len().min(b.len()) as f64 * 0.8
}

fn normalize_quotes(text: &str) -> String {
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let text = text.replace(['“', '”'], "\"").replace(['‘', '’'], "'");
    regex(&SPACE, r"\s+").replace_all(&text, " ").into_owned()
}

fn word_set(text: &str) -> HashSet<String> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    regex(&WORD, r"[\p{L}\p{N}][\p{L}\p{N}'’-]*")
        .find_iter(&text.to_lowercase())
        .map(|m| {
            let word = m.as_str();
            let word = word.trim_end_matches(['\'', '’', '-']);
            word.strip_suffix("'s")
                .or_else(|| word.strip_suffix("’s"))
                .unwrap_or(word)
                .to_owned()
        })
        .collect()
}

fn failure_restated(before_raw: &str, after_raw: &str, word: &str) -> bool {
    static FAILURE: OnceLock<Regex> = OnceLock::new();
    static LETTERS: OnceLock<Regex> = OnceLock::new();
    if !regex(
        &FAILURE,
        r"(?i)(?-u:\b)(?:wrong|errors?|fail(?:s|ed|ure|ures)?|problems?|unable|oops|unsuccessful|couldn['’]t|cannot|can['’]t)(?-u:\b)",
    )
    .is_match(before_raw)
    {
        return false;
    }
    let stem = |value: &str| {
        for ending in ["ing", "ed", "es", "e", "s"] {
            if let Some(base) = value.strip_suffix(ending) {
                return base.to_owned();
            }
        }
        value.to_owned()
    };
    let target = stem(word);
    if target.chars().count() < 3 {
        return false;
    }
    let in_original = regex(&LETTERS, r"\p{L}+")
        .find_iter(&before_raw.to_lowercase())
        .any(|m| stem(m.as_str()) == target);
    let failure = Regex::new(&format!(
        r"(?i)(?-u:\b)(?:could\s+not|couldn['’]t|cannot|can\s+not|can['’]t|unable\s+to|fail(?:s|ed)?\s+to|(?:did|do|does)\s+not|didn['’]t)\s+(?:be\s+)?{}(?-u:\b)",
        regex::escape(word)
    ))
    .unwrap();
    in_original && failure.is_match(after_raw)
}

fn compare_text(
    before: &TextFacts,
    after: &TextFacts,
    c: &mut CollectorState,
    english: bool,
    key: Option<&str>,
) {
    let prefix = key.map_or_else(String::new, |key| format!("{key}: "));
    let (missing, added) = diff_counts(&before.placeholders, &after.placeholders);
    if !missing.is_empty() || !added.is_empty() {
        let mut parts = Vec::new();
        if !missing.is_empty() {
            parts.push(format!("missing {}", show(&missing, 5)));
        }
        if !added.is_empty() {
            parts.push(format!("added {}", show(&added, 5)));
        }
        c.error(
            "placeholder-changed",
            format!("{prefix}placeholders changed: {}", parts.join("; ")),
        );
    }
    c.tally(
        "placeholders",
        before.placeholders.len(),
        before.placeholders.len() - missing.len(),
    );
    let (tags_missing, tags_added) = diff_counts(&before.tags, &after.tags);
    if !tags_missing.is_empty() || !tags_added.is_empty() {
        let mut parts = Vec::new();
        if !tags_missing.is_empty() {
            parts.push(format!("missing {}", show(&tags_missing, 5)));
        }
        if !tags_added.is_empty() {
            parts.push(format!("added {}", show(&tags_added, 5)));
        }
        c.error(
            "tag-changed",
            format!("{prefix}markup tags changed: {}", parts.join("; ")),
        );
    }

    let (numbers_missing, numbers_added) = diff_counts(&before.numbers, &after.numbers);
    c.tally(
        "numbers",
        before.numbers.len(),
        before.numbers.len() - numbers_missing.len(),
    );
    if !numbers_missing.is_empty() {
        c.error(
            "number-missing",
            format!(
                "{prefix}numbers lost or changed: {}",
                show(&numbers_missing, 5)
            ),
        );
    }
    if !numbers_added.is_empty() {
        let known_before: HashSet<&String> = before.numbers.iter().collect();
        let (hard, soft): (Vec<String>, Vec<String>) = numbers_added
            .into_iter()
            .partition(|number| after.digits.contains(number) && !known_before.contains(number));
        if !hard.is_empty() {
            c.error(
                "number-added",
                format!(
                    "{prefix}numbers added that the original does not have: {}",
                    show(&hard, 5)
                ),
            );
        } else if !soft.is_empty() {
            c.warn(
                "number-added",
                format!(
                    "{prefix}counts added in words: {}. Check that they are in the original",
                    show(&soft, 5)
                ),
            );
        }
    }

    let lost_identifiers: Vec<String> = before
        .identifiers
        .iter()
        .filter(|id| {
            !after.raw.contains(id.as_str())
                || (token_uses(&before.raw, id) > 0 && token_uses(&after.raw, id) == 0)
        })
        .cloned()
        .collect();
    if !lost_identifiers.is_empty() {
        c.error(
            "identifier-missing",
            format!(
                "{prefix}identifiers, paths or names changed: {}",
                show(&lost_identifiers, 5)
            ),
        );
    }
    let fewer: Vec<String> = before
        .identifiers
        .iter()
        .filter(|id| {
            !lost_identifiers.contains(id)
                && token_uses(&after.raw, id) < token_uses(&before.raw, id)
        })
        .cloned()
        .collect();
    if !fewer.is_empty() {
        let mut known = tokens_of(&before.raw);
        known.extend(before.identifiers.iter().cloned());
        let mut fresh: HashSet<String> = tokens_of(&after.raw);
        fresh.extend(after.identifiers.iter().cloned());
        let altered: Vec<String> = fewer
            .iter()
            .filter_map(|id| {
                fresh
                    .iter()
                    .find(|token| looks_altered(id, token))
                    .map(|copy| format!("\"{id}\" may now read \"{copy}\" in one place"))
            })
            .collect();
        if !altered.is_empty() {
            let more = if altered.len() > 5 {
                format!(" (+{} more)", altered.len() - 5)
            } else {
                String::new()
            };
            c.warn(
                "identifier-altered",
                format!(
                    "{prefix}a copy of a name, path or address may have been changed: {}{more}",
                    altered
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            );
        }
    }

    let stripped = after
        .identifiers
        .iter()
        .fold(after.raw.clone(), |text, id| text.replace(id.as_str(), " "));
    let after_words = word_set(&stripped);
    let lost_entities: Vec<String> = before
        .entities
        .iter()
        .filter(|entity| !after_words.contains(&entity.to_lowercase()))
        .cloned()
        .collect();
    c.tally(
        "names",
        before.entities.len(),
        before.entities.len() - lost_entities.len(),
    );
    if !lost_entities.is_empty() {
        c.warn(
            "entity-missing",
            format!(
                "{prefix}names no longer present: {}",
                show(&lost_entities, 5)
            ),
        );
    }

    let lost_acronyms: Vec<String> = before
        .acronyms
        .iter()
        .filter(|acronym| {
            !Regex::new(&format!(
                r"(?:^|[^\p{{L}}\p{{N}}]){}(?:$|[^\p{{L}}\p{{N}}])",
                regex::escape(acronym)
            ))
            .unwrap()
            .is_match(&after.cleaned)
        })
        .cloned()
        .collect();
    if !lost_acronyms.is_empty() {
        c.warn(
            "acronym-missing",
            format!(
                "{prefix}acronyms no longer present: {}",
                show(&lost_acronyms, 5)
            ),
        );
    }

    let after_quoted = normalize_quotes(&after.cleaned);
    let lost_quotes: Vec<String> = before
        .quotes
        .iter()
        .filter(|quote| !after_quoted.contains(&normalize_quotes(quote)))
        .cloned()
        .collect();
    c.tally(
        "quotes",
        before.quotes.len(),
        before.quotes.len() - lost_quotes.len(),
    );
    if !lost_quotes.is_empty() {
        c.warn(
            "quote-changed",
            format!("{prefix}quoted text changed: {}", show(&lost_quotes, 3)),
        );
    }

    if !english {
        return;
    }
    let b = &before.tone;
    let a = &after.tone;
    let (negations_missing, negations_added) = diff_negations(&b.negated, &a.negated);
    let swapped = negations_missing.len().min(negations_added.len());
    let dropped: Vec<String> = negations_missing[swapped..].to_vec();
    let added_words: Vec<String> = negations_added[swapped..]
        .iter()
        .filter(|word| !failure_restated(&before.raw, &after.raw, word))
        .cloned()
        .collect();
    if swapped > 0 {
        c.warn(
            "negation-reworded",
            format!(
                "{prefix}negated words changed from {} to {}. Check that the meaning is the same",
                show(&negations_missing[..swapped], 5),
                show(&negations_added[..swapped], 5)
            ),
        );
    }
    if !dropped.is_empty() {
        c.warn(
            "negation-dropped",
            format!(
                "{prefix}a negation may be lost or flipped. The original negates: {}",
                show(&dropped, 5)
            ),
        );
    }
    if !added_words.is_empty() {
        c.warn(
            "negation-added",
            format!(
                "{prefix}the rewrite negates words the original does not: {}",
                show(&added_words, 5)
            ),
        );
    }
    let modals: HashSet<&str> = ["may", "might", "could"].into_iter().collect();
    let available = if key.is_none() {
        a.modal_hedges
    } else {
        a.possibility
    };
    let (hedge_missing, _) = diff_counts(&b.hedge_words, &a.hedge_words);
    let lost_hedges: Vec<String> = hedge_missing
        .into_iter()
        .filter(|word| !(modals.contains(word.as_str()) && available >= b.modal_hedges))
        .collect();
    c.tally(
        "hedges",
        b.hedge_words.len(),
        b.hedge_words.len() - lost_hedges.len(),
    );
    if !lost_hedges.is_empty() {
        c.warn(
            "hedges-removed",
            format!(
                "{prefix}hedges removed: {}. The rewrite may sound more certain than the original",
                show(&lost_hedges, 5)
            ),
        );
    }
    let lost_conditions = diff_counts(&b.conditions, &a.conditions).0;
    c.tally(
        "conditions",
        b.conditions.len(),
        b.conditions.len() - lost_conditions.len(),
    );
    if !lost_conditions.is_empty() {
        c.warn(
            "conditions-removed",
            format!(
                "{prefix}words that limit a rule were removed: {}. The rule may now apply more widely than the original says",
                show(&lost_conditions, 5)
            ),
        );
    }
    if a.examples > b.examples {
        c.warn(
            "example-added",
            format!(
                "{prefix}the rewrite adds an example the original does not have (\"for example\", \"such as\", \"e.g.\"). Remove it, or check that the original says the same"
            ),
        );
    }
    if a.explainers > b.explainers {
        c.warn(
            "explanation-added",
            format!(
                "{prefix}the rewrite adds an explanation the original does not have (\"which means\", \"in other words\", \"i.e.\"). Remove it, or check that the original says the same"
            ),
        );
    }
    if a.absolutes > b.absolutes {
        c.warn(
            "absolutes-added",
            format!(
                "{prefix}absolute words (always, never, every, guarantee) went from {} to {}",
                b.absolutes, a.absolutes
            ),
        );
    }
}

fn same_block(a: &str, b: &str) -> bool {
    let clean = |text: &str| {
        text.replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    };
    clean(a) == clean(b)
}

fn first_difference(a: &str, b: &str) -> Option<(usize, String, String)> {
    let left: Vec<&str> = a.split('\n').collect();
    let right: Vec<&str> = b.split('\n').collect();
    for i in 0..left.len().max(right.len()) {
        let was = left.get(i).copied().unwrap_or("(missing)");
        let now = right.get(i).copied().unwrap_or("(missing)");
        if was.trim_end() != now.trim_end() {
            return Some((i + 1, was.to_owned(), now.to_owned()));
        }
    }
    None
}

fn trim_slice(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

fn compare_sequences(
    label: &str,
    code: &str,
    before: &[String],
    after: &[String],
    c: &mut CollectorState,
) {
    if before.len() != after.len() {
        c.error(
            code,
            format!(
                "{label} count changed from {} to {}",
                before.len(),
                after.len()
            ),
        );
        return;
    }
    for (i, block) in before.iter().enumerate() {
        if same_block(block, &after[i]) {
            continue;
        }
        let detail =
            first_difference(block, &after[i]).map_or_else(String::new, |(line, was, now)| {
                format!(
                    " (line {line}: \"{}\" became \"{}\")",
                    trim_slice(&was, 60),
                    trim_slice(&now, 60)
                )
            });
        c.error(code, format!("{label} {} changed{detail}", i + 1));
    }
}

fn compare_prose(before: &str, after: &str, english: bool, c: &mut CollectorState) {
    let b = protected_regions(before);
    let a = protected_regions(after);
    if !same_block(&b.front_matter, &a.front_matter) {
        c.error("front-matter-changed", "front matter changed".to_owned());
    }
    compare_sequences("code block", "code-changed", &b.fences, &a.fences, c);
    compare_sequences(
        "protected region",
        "protected-region-changed",
        &b.ignored,
        &a.ignored,
        c,
    );
    let fences_kept = if b.fences.len() == a.fences.len() {
        b.fences
            .iter()
            .zip(&a.fences)
            .filter(|(left, right)| same_block(left, right))
            .count()
    } else {
        0
    };
    let code_before = inline_code_of(&b.prose);
    let code_after = inline_code_of(&a.prose);
    let (code_missing, code_added) = diff_counts(&code_before, &code_after);
    c.tally(
        "code",
        code_before.len() + b.fences.len(),
        code_before.len() - code_missing.len() + fences_kept,
    );
    if !code_missing.is_empty() {
        c.error(
            "inline-code-changed",
            format!("inline code lost or changed: {}", show(&code_missing, 5)),
        );
    }
    if !code_added.is_empty() {
        c.warn(
            "inline-code-added",
            format!("inline code added: {}", show(&code_added, 5)),
        );
    }

    let links_before = links_of(&b.prose);
    let links_after = links_of(&a.prose);
    let (links_missing, links_added) = diff_counts(&links_before.targets, &links_after.targets);
    c.tally(
        "links",
        links_before.targets.len(),
        links_before.targets.len() - links_missing.len(),
    );
    if !links_missing.is_empty() {
        c.error(
            "link-missing",
            format!("link targets lost or changed: {}", show(&links_missing, 5)),
        );
    }
    let pair_key = |pair: &super::facts::LinkPair| format!("{}\u{0}{}", pair.words, pair.target);
    let pairs_before: Vec<String> = link_pairs_of(&b.prose).iter().map(pair_key).collect();
    let pairs_after: Vec<String> = link_pairs_of(&a.prose).iter().map(pair_key).collect();
    let (pairs_missing, pairs_added) = diff_counts(&pairs_before, &pairs_after);
    let mut arrived: HashMap<String, String> = HashMap::new();
    for key in &pairs_added {
        if let Some((words, target)) = key.split_once('\u{0}') {
            arrived.insert(words.to_owned(), target.to_owned());
        }
    }
    let lost_targets: HashSet<String> = links_missing.iter().cloned().collect();
    let mut redirected: Vec<String> = Vec::new();
    for key in &pairs_missing {
        if let Some((words, target)) = key.split_once('\u{0}')
            && let Some(now) = arrived.get(words)
            && !lost_targets.contains(target)
        {
            let message = format!("\"{words}\" pointed to {target} and now points to {now}");
            if !redirected.contains(&message) {
                redirected.push(message);
            }
        }
    }
    if !redirected.is_empty() {
        c.error(
            "link-moved",
            format!(
                "a link now points somewhere else: {}",
                redirected
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        );
    }
    if !links_added.is_empty() {
        c.warn(
            "link-added",
            format!("link targets added: {}", show(&links_added, 5)),
        );
    }
    let (urls_missing, urls_added) = diff_counts(&links_before.bare, &links_after.bare);
    let urls_kept: HashSet<&String> = links_after.bare.iter().collect();
    let urls_lost: Vec<String> = urls_missing
        .into_iter()
        .filter(|url| !urls_kept.contains(url) || !urls_added.is_empty())
        .collect();
    if !urls_lost.is_empty() {
        c.error(
            "url-missing",
            format!("URLs lost or changed: {}", show(&urls_lost, 5)),
        );
    }

    let (images_missing, images_added) = diff_counts(&images_of(&b.prose), &images_of(&a.prose));
    if !images_missing.is_empty() || !images_added.is_empty() {
        c.error("image-changed", "images changed".to_owned());
    }

    let (comments_missing, comments_added) =
        diff_counts(&comments_of(&b.prose), &comments_of(&a.prose));
    if !comments_missing.is_empty() || !comments_added.is_empty() {
        let mut items = comments_missing;
        items.extend(comments_added);
        c.warn(
            "comments-changed",
            format!("HTML comments changed: {}", show(&items, 5)),
        );
    }

    let tables_before = tables_of(&b.prose);
    let tables_after = tables_of(&a.prose);
    if tables_before.rows != tables_after.rows
        || tables_before.columns != tables_after.columns
        || tables_before.separators != tables_after.separators
    {
        c.error(
            "table-changed",
            format!(
                "table shape changed ({} rows × {} columns became {} × {})",
                tables_before.rows, tables_before.columns, tables_after.rows, tables_after.columns
            ),
        );
    }

    let headings_before = headings_of(&b.prose);
    let headings_after = headings_of(&a.prose);
    if headings_before.len() != headings_after.len() {
        c.warn(
            "heading-count",
            format!(
                "heading count went from {} to {}",
                headings_before.len(),
                headings_after.len()
            ),
        );
    } else if headings_before
        .iter()
        .zip(&headings_after)
        .any(|(left, right)| left.level != right.level)
    {
        c.warn("heading-levels", "heading levels changed".to_owned());
    }

    let lists_before = lists_of(&b.prose);
    let lists_after = lists_of(&a.prose);
    if lists_after.numbered < lists_before.numbered || lists_after.bullets < lists_before.bullets {
        c.warn(
            "list-items",
            format!(
                "list items changed: numbered {} to {}, bullets {} to {}. Check that no step or point was dropped, merged or moved into a paragraph",
                lists_before.numbered, lists_after.numbered, lists_before.bullets, lists_after.bullets
            ),
        );
    }
    if lists_before.checked != lists_after.checked
        || lists_before.unchecked != lists_after.unchecked
    {
        c.warn(
            "task-boxes",
            format!(
                "task boxes changed: checked {} to {}, unchecked {} to {}",
                lists_before.checked,
                lists_after.checked,
                lists_before.unchecked,
                lists_after.unchecked
            ),
        );
    }

    compare_text(
        &text_facts(&fact_text(&b.prose), false),
        &text_facts(&fact_text(&a.prose), false),
        c,
        english,
        None,
    );
}

fn wrapper_findings(source: &str, options: &LintOptions) -> Result<Vec<Finding>, String> {
    let article = LintOptions {
        profile: Some("article".to_owned()),
        level: options.level.clone(),
        format: options.format.clone(),
        file: options.file.clone(),
        ..Default::default()
    };
    Ok(lint_source(source, &article)?
        .findings
        .into_iter()
        .filter(|finding| WRAPPER_RULES.contains(&finding.rule.as_str()))
        .collect())
}

fn weight_of(report: &Report, rule: &str) -> f64 {
    report
        .by_rule
        .iter()
        .find(|entry| entry.rule == rule)
        .map_or(0.0, |entry| entry.weight.0)
}

fn signature(finding: &Finding) -> String {
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let raw = finding.matched.as_ref().unwrap_or(&finding.quote);
    format!(
        "{}:{}",
        finding.rule,
        regex(&SPACE, r"\s+").replace_all(&raw.to_lowercase().replace(['’', '‘'], "'"), " ")
    )
}

struct Context {
    profile: String,
    level: String,
    format: String,
    file: Option<String>,
    column: Option<String>,
}

fn burstiness_band(report: &Report) -> Option<String> {
    if (report.metrics.sentences.0 as usize) < BURSTINESS_MIN_SENTENCES {
        return None;
    }
    Some(
        if report.metrics.burstiness.0 < EVEN_BELOW {
            "even"
        } else {
            "varied"
        }
        .to_owned(),
    )
}

fn lint_warnings(
    was: &Report,
    now: &Report,
    context: &Context,
    c: &mut CollectorState,
    english: bool,
    max_growth: f64,
) -> Result<(), String> {
    let options = LintOptions {
        profile: Some(context.profile.clone()),
        level: Some(context.level.clone()),
        format: Some(context.format.clone()),
        file: context.file.clone(),
        column: context.column.clone(),
        ..Default::default()
    };
    let mut inherited: HashMap<String, usize> = HashMap::new();
    for finding in wrapper_findings("", &options)? {
        *inherited.entry(signature(&finding)).or_default() += 1;
    }
    let _ = inherited;

    let mut introduced: Vec<(&str, f64)> = now
        .by_rule
        .iter()
        .filter(|entry| entry.kind == "slop")
        .map(|entry| {
            (
                entry.rule.as_str(),
                round(entry.weight.0 - weight_of(was, &entry.rule), 2),
            )
        })
        .filter(|(_, grew)| *grew > 0.0)
        .collect();
    introduced.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    if introduced.iter().map(|(_, grew)| grew).sum::<f64>() >= 2.0 {
        let rules = introduced
            .iter()
            .take(4)
            .map(|(rule, _)| *rule)
            .collect::<Vec<_>>()
            .join(", ");
        c.warn(
            "more-tells",
            format!(
                "the rewrite adds stock phrases or padding patterns: {rules} (slop weight {} to {})",
                js_number(was.totals.slop_weight.0),
                js_number(now.totals.slop_weight.0)
            ),
        );
    }
    if english && now.scores.slop_band != "clean" {
        c.warn(
            "slop-remains",
            format!(
                "the rewrite still scores {} slop per 1k words ({}). Run lint to see what is left",
                js_number(now.scores.slop.0),
                now.scores.slop_band
            ),
        );
    }
    if english
        && now.scores.clarity.0 > was.scores.clarity.0 + 5.0
        && now.scores.clarity_band != "clear"
    {
        c.warn(
            "less-clear",
            format!(
                "clarity score got worse ({} to {} per 1k words)",
                js_number(was.scores.clarity.0),
                js_number(now.scores.clarity.0)
            ),
        );
    }
    if context.format == "prose"
        && now.metrics.sentences.0 as usize >= BURSTINESS_MIN_SENTENCES
        && now.metrics.burstiness.0 < EVEN_BELOW
        && was.metrics.burstiness.0 - now.metrics.burstiness.0 >= 0.08
    {
        c.warn(
            "metronome",
            format!(
                "sentence lengths are now very even (spread {}, was {}). Vary the rhythm",
                js_number(now.metrics.burstiness.0),
                js_number(was.metrics.burstiness.0)
            ),
        );
    }
    let growth = if was.metrics.words.0 != 0.0 {
        now.metrics.words.0 / was.metrics.words.0
    } else {
        1.0
    };
    if growth > max_growth && now.metrics.words.0 - was.metrics.words.0 >= 5.0 {
        c.warn(
            "grew",
            format!(
                "the text grew by {}% ({} to {} words)",
                ((growth - 1.0) * 100.0).round() as i64,
                js_number(was.metrics.words.0),
                js_number(now.metrics.words.0)
            ),
        );
    }
    if context.format == "prose" && was.metrics.words.0 >= 40.0 && growth < 0.5 {
        c.warn(
            "shrank",
            format!(
                "the text lost {}% of its words. Check that no content was dropped",
                ((1.0 - growth) * 100.0).round() as i64
            ),
        );
    }
    Ok(())
}

fn wrapper_error(
    before: &str,
    after: &str,
    context: &Context,
    c: &mut CollectorState,
) -> Result<(), String> {
    let options = LintOptions {
        profile: Some(context.profile.clone()),
        level: Some(context.level.clone()),
        format: Some(context.format.clone()),
        file: context.file.clone(),
        column: context.column.clone(),
        ..Default::default()
    };
    let mut inherited: HashMap<String, usize> = HashMap::new();
    for finding in wrapper_findings(before, &options)? {
        *inherited.entry(signature(&finding)).or_default() += 1;
    }
    for finding in wrapper_findings(after, &options)? {
        let key = signature(&finding);
        let left = inherited.get(&key).copied().unwrap_or(0);
        if left > 0 {
            inherited.insert(key, left - 1);
            continue;
        }
        c.error(
            "wrapper-text",
            format!(
                "the rewrite contains assistant or template text: \"{}\"",
                finding.quote
            ),
        );
        break;
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct CheckOptions {
    pub profile: Option<String>,
    pub level: Option<String>,
    pub format: Option<String>,
    pub file: Option<String>,
    pub column: Option<String>,
    pub max_growth: Option<f64>,
}

pub(crate) fn check_rewrite(before: &str, after: &str, options: &CheckOptions) -> CheckResult {
    let requested = options.profile.clone().unwrap_or_else(|| "auto".to_owned());
    let profile = if requested == "auto" {
        infer_profile(options.file.as_deref(), before, options.format.as_deref()).to_owned()
    } else {
        requested
    };
    let format = choose_format(
        options.file.as_deref(),
        &profile,
        options.format.as_deref(),
        before,
    );
    let level = options
        .level
        .clone()
        .unwrap_or_else(|| "standard".to_owned());
    let structured = format == "lines" || matches!(format.as_str(), "json" | "kv" | "csv" | "xml");
    let max_growth = options.max_growth.unwrap_or(if structured {
        DEFAULT_STRING_GROWTH
    } else {
        DEFAULT_PROSE_GROWTH
    });
    let line_ends = |text: &str| {
        if structured {
            text.to_owned()
        } else {
            text.replace("\r\n", "\n").replace('\r', "\n")
        }
    };
    let was = line_ends(before);
    let now = line_ends(after);
    let english = if format == "xml" {
        android_strings_look_english(&was)
    } else if is_entry_format(&format) || format == "lines" {
        looks_english(&was)
    } else {
        document_looks_english(&was)
    };
    let mut c = CollectorState::new();
    let identical = before == after;
    if !identical && after.trim().is_empty() && !before.trim().is_empty() {
        c.error("rewrite-empty", "the rewrite is empty".to_owned());
    }
    if !identical && before.trim().is_empty() && !after.trim().is_empty() {
        c.error(
            "original-empty",
            "the original is empty, so every word of the rewrite is new and nothing can be compared"
                .to_owned(),
        );
    }
    let context = Context {
        profile: profile.clone(),
        level: level.clone(),
        format: format.clone(),
        file: options.file.clone(),
        column: options.column.clone(),
    };
    let mut strings: Option<(usize, usize)> = None;
    if !identical && !after.trim().is_empty() {
        if is_entry_format(&format) {
            strings = Some(compare_structured(
                &was,
                &now,
                &format,
                &mut c,
                STRING_GROWTH,
                options.column.as_deref(),
            ));
        } else if format == "lines" {
            compare_lines(&was, &now, &mut c, STRING_GROWTH);
        } else {
            compare_prose(&was, &now, english, &mut c);
        }
        compare_xml(
            before,
            after,
            &mut c,
            options.file.as_deref(),
            format == "xml",
        );
    }
    if strings.is_some() && english {
        let before_voice = c.voice_before;
        let after_voice = c.voice_after;
        compare_voice(&before_voice, &after_voice, &profile, &level, &mut c);
    }
    let mut stats = None;
    if !identical && !after.trim().is_empty() {
        let lint_options = LintOptions {
            profile: Some(profile.clone()),
            level: Some(level.clone()),
            format: Some(format.clone()),
            file: options.file.clone(),
            column: options.column.clone(),
            ..Default::default()
        };
        let was_report = lint_source(&was, &lint_options);
        let now_report = lint_source(&now, &lint_options);
        if let (Ok(was_report), Ok(now_report)) = (was_report, now_report) {
            wrapper_error(&was, &now, &context, &mut c).ok();
            lint_warnings(
                &was_report,
                &now_report,
                &context,
                &mut c,
                english,
                max_growth,
            )
            .ok();
            let sentence_report: Option<SentenceReport> = if format == "prose"
                && !identical
                && !after.trim().is_empty()
                && is_latin_script(&was)
            {
                Some(compare_sentences(
                    &was,
                    &now,
                    options.file.as_deref(),
                    Some(&was_report.findings),
                ))
            } else {
                None
            };
            let sentences_stats = sentence_report.as_ref().and_then(|sentences| {
                moved_facts(sentences, &mut c, &was, &now, options.file.as_deref());
                if english {
                    Some(sentence_changes(
                        sentences,
                        &was_report.findings,
                        &profile,
                        &level,
                        &mut c,
                    ))
                } else {
                    None
                }
            });
            let growth = if was_report.metrics.words.0 != 0.0 {
                now_report.metrics.words.0 / was_report.metrics.words.0
            } else {
                1.0
            };
            stats = Some(Stats {
                changes: Changes {
                    tells: tell_changes(&was_report, &now_report),
                    sentences: sentences_stats,
                    facts: c.facts.clone(),
                    strings: strings.map(|(total, changed)| StringsChanges {
                        total,
                        changed,
                        shorter: c.lengths.0,
                        longer: c.lengths.1,
                    }),
                },
                words: Words {
                    before: was_report.metrics.words.0 as usize,
                    after: now_report.metrics.words.0 as usize,
                    growth: round(growth, 2).into(),
                },
                slop: ScorePair {
                    before: was_report.scores.slop.0.into(),
                    after: now_report.scores.slop.0.into(),
                    before_band: was_report.scores.slop_band.clone(),
                    after_band: now_report.scores.slop_band.clone(),
                },
                clarity: ScorePair {
                    before: was_report.scores.clarity.0.into(),
                    after: now_report.scores.clarity.0.into(),
                    before_band: was_report.scores.clarity_band.clone(),
                    after_band: now_report.scores.clarity_band.clone(),
                },
                burstiness: BurstPair {
                    before: was_report.metrics.burstiness.0.into(),
                    after: now_report.metrics.burstiness.0.into(),
                    before_band: burstiness_band(&was_report),
                    after_band: burstiness_band(&now_report),
                },
                strings: strings.map(|(total, changed)| StringsStats { total, changed }),
            });
        }
    }
    CheckResult {
        ok: c.errors.is_empty(),
        identical,
        format,
        profile,
        level,
        english,
        errors: c.errors,
        warnings: c.warnings,
        stats,
    }
}

fn non_empty_lines(source: &str) -> Vec<(usize, String)> {
    source
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .enumerate()
        .map(|(index, text)| (index + 1, text.to_owned()))
        .filter(|(_, text)| !text.trim().is_empty())
        .collect()
}

struct StructuredView {
    key: String,
    value: String,
    locked: bool,
    start: usize,
    end: usize,
}

fn json_views(source: &str) -> Result<Vec<StructuredView>, String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut views = Vec::new();
    for string in parse_json_strings(source)? {
        let base = entry_key(&string);
        let count = {
            let entry = seen.entry(base.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let key = if count > 1 {
            format!("{base}#{count}")
        } else {
            base
        };
        let locked = string.meta || !looks_translatable(&string.value);
        views.push(StructuredView {
            key,
            value: string.value,
            locked,
            start: string.start,
            end: string.end,
        });
    }
    Ok(views)
}

fn structured_views(
    source: &str,
    format: &str,
    column: Option<&str>,
) -> Result<Vec<StructuredView>, String> {
    if format == "json" {
        return json_views(source);
    }
    Ok(parse_structured(source, format, column)?
        .into_iter()
        .map(|entry| {
            let value = entry.text;
            let locked = entry.locked || !looks_translatable(&value);
            StructuredView {
                key: entry.key,
                value,
                locked,
                start: entry.start,
                end: entry.end,
            }
        })
        .collect())
}

fn json_skeleton(source: &str) -> Result<String, String> {
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let mut out = String::new();
    let mut cursor = 0usize;
    for string in parse_json_strings(source)? {
        out.push_str(&source[cursor..string.start]);
        out.push_str("\"\"");
        cursor = string.end;
    }
    out.push_str(&source[cursor..]);
    Ok(regex(&SPACE, r"[\s\u{feff}]+")
        .replace_all(&out, "")
        .into_owned())
}

fn skeleton_of_views(source: &str, views: &[StructuredView]) -> String {
    let mut rest = String::new();
    let mut at = 0usize;
    for view in views {
        rest.push_str(&source[at..view.start]);
        at = view.end;
    }
    rest.push_str(&source[at..]);
    rest.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end()
        .to_owned()
}

fn xml_skeleton(source: &str, views: &[StructuredView]) -> String {
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let body = skeleton_of_views(source, views);
    let body = regex(&COMMENT, r"(?s)<!--.*?-->").replace_all(&body, "");
    regex(&SPACE, r"[\s\u{feff}]+")
        .replace_all(&body, "")
        .into_owned()
}

fn compare_structured(
    before: &str,
    after: &str,
    format: &str,
    c: &mut CollectorState,
    max_growth: f64,
    column: Option<&str>,
) -> (usize, usize) {
    let was = match structured_views(before, format, column) {
        Ok(views) => views,
        Err(message) => {
            c.error(
                "invalid-original",
                format!("the original does not parse as {format}: {message}"),
            );
            return (0, 0);
        }
    };
    let now = match structured_views(after, format, column) {
        Ok(views) => views,
        Err(message) => {
            c.error(
                "invalid-rewrite",
                format!("the rewrite does not parse as {format}: {message}"),
            );
            return (was.len(), 0);
        }
    };

    if format == "json" {
        let before_skeleton = json_skeleton(before).unwrap_or_default();
        let after_skeleton = json_skeleton(after).unwrap_or_default();
        if before_skeleton != after_skeleton {
            c.error(
                "structure-changed",
                "keys, numbers, booleans, nesting or order changed outside the string values"
                    .to_owned(),
            );
        }
    }
    let csv_skeleton = |source: &str, column: Option<&str>| {
        parse_structured(source, "csv", column)
            .map(|entries| super::structured::skeleton_of(source, &entries))
            .unwrap_or_default()
    };
    if format == "csv" && csv_skeleton(before, column) != csv_skeleton(after, column) {
        c.error(
            "structure-changed",
            "a header, key, delimiter, row or cell outside the text column changed".to_owned(),
        );
    }
    if format == "kv" {
        let lost = diff_counts(&kv_comments(before), &kv_comments(after));
        if !lost.0.is_empty() || !lost.1.is_empty() {
            let mut items = lost.0;
            items.extend(lost.1);
            c.warn(
                "comments-changed",
                format!("comment lines changed: {}", show(&items, 5)),
            );
        }
    }
    if format == "xml" {
        if xml_skeleton(before, &was) != xml_skeleton(after, &now) {
            c.error(
                "structure-changed",
                "an element, attribute or text outside the strings changed".to_owned(),
            );
        }
        let lost = diff_counts(&comments_of(before), &comments_of(after));
        if !lost.0.is_empty() || !lost.1.is_empty() {
            let mut items = lost.0;
            items.extend(lost.1);
            c.warn(
                "comments-changed",
                format!("XML comments changed: {}", show(&items, 5)),
            );
        }
    }

    let after_by_key: HashMap<&str, &StructuredView> =
        now.iter().map(|view| (view.key.as_str(), view)).collect();
    let before_keys: HashSet<&str> = was.iter().map(|view| view.key.as_str()).collect();
    let missing: Vec<String> = was
        .iter()
        .filter(|view| !after_by_key.contains_key(view.key.as_str()))
        .map(|view| view.key.clone())
        .collect();
    let added: Vec<String> = now
        .iter()
        .filter(|view| !before_keys.contains(view.key.as_str()))
        .map(|view| view.key.clone())
        .collect();
    if !missing.is_empty() {
        c.error(
            "key-missing",
            format!("keys missing from the rewrite: {}", show(&missing, 5)),
        );
    }
    if !added.is_empty() {
        c.error(
            "key-added",
            format!("keys added by the rewrite: {}", show(&added, 5)),
        );
    }

    let mut changed = 0usize;
    for view in &was {
        let Some(other) = after_by_key.get(view.key.as_str()) else {
            continue;
        };
        if other.value == view.value {
            continue;
        }
        if view.locked {
            let before_value: String = view.value.chars().take(50).collect();
            let after_value: String = other.value.chars().take(50).collect();
            c.error(
                "locked-string-changed",
                format!(
                    "{}: value is not UI text and must not change (\"{before_value}\" became \"{after_value}\")",
                    view.key
                ),
            );
            continue;
        }
        if compare_string_pair(&view.key, &view.value, &other.value, c, max_growth) {
            changed += 1;
        }
    }
    (was.iter().filter(|view| !view.locked).count(), changed)
}

fn compare_xml(
    before: &str,
    after: &str,
    c: &mut CollectorState,
    file: Option<&str>,
    syntax_reported: bool,
) {
    let trimmed = before
        .strip_prefix('\u{feff}')
        .unwrap_or(before)
        .trim_start();
    if !trimmed.starts_with('<') {
        return;
    }
    let was = super::xml::inspect_xml(before);
    if was.error.is_some() {
        return;
    }
    let now = super::xml::inspect_xml(after);
    if let Some((message, line)) = now.error {
        if !syntax_reported {
            c.error(
                "invalid-rewrite",
                format!("the rewrite does not parse as xml: {message} at line {line}"),
            );
        }
        return;
    }
    if !super::xml::is_android_resources(before, file) {
        return;
    }
    let key_of =
        |problem: &super::xml::AndroidProblem| format!("{}\n{}", problem.problem, problem.string);
    let mut known: HashMap<String, usize> = HashMap::new();
    for problem in &was.android {
        *known.entry(key_of(problem)).or_insert(0) += 1;
    }
    for problem in &now.android {
        let key = key_of(problem);
        let left = known.get(&key).copied().unwrap_or(0);
        if left > 0 {
            known.insert(key, left - 1);
            continue;
        }
        let shown: String = if problem.string.chars().count() > 60 {
            format!("{}...", problem.string.chars().take(57).collect::<String>())
        } else {
            problem.string.clone()
        };
        let message = format!(
            "line {}: {}: \"{}\"",
            problem.line,
            super::xml::android_problem_message(problem.problem),
            shown
        );
        if problem.problem == "quote" {
            c.error("android-quote", message);
        } else {
            c.warn("android-apostrophe", message);
        }
    }
}

fn android_strings_look_english(source: &str) -> bool {
    match parse_structured(source, "xml", None) {
        Ok(entries) => looks_english(
            &entries
                .iter()
                .filter(|entry| !entry.locked)
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Err(_) => looks_english(source),
    }
}

fn compare_string_pair(
    key: &str,
    was: &str,
    now: &str,
    c: &mut CollectorState,
    max_growth: f64,
) -> bool {
    static NEWLINE: OnceLock<Regex> = OnceLock::new();
    if was == now {
        return false;
    }
    if now.trim().is_empty() {
        c.error("string-emptied", format!("{key}: string is now empty"));
        return true;
    }
    compare_text(
        &text_facts(was, true),
        &text_facts(now, true),
        c,
        true,
        Some(key),
    );
    let word_count = |text: &str| text.split_whitespace().count();
    if word_count(now) * 3 >= word_count(was) * 2 {
        add_voice(&mut c.voice_before, was);
        add_voice(&mut c.voice_after, now);
    }
    if now.len() < was.len() {
        c.lengths.0 += 1;
    } else if now.len() > was.len() {
        c.lengths.1 += 1;
    }
    let newlines = |text: &str| regex(&NEWLINE, r"\n").find_iter(text).count();
    if newlines(was) != newlines(now) {
        c.warn(
            "newline-changed",
            format!(
                "{key}: line breaks went from {} to {}",
                newlines(was),
                newlines(now)
            ),
        );
    }
    if now.len() as f64 > was.len() as f64 * max_growth && now.len().saturating_sub(was.len()) >= 8
    {
        c.warn(
            "string-grew",
            format!(
                "{key}: {} characters became {}. Check that it still fits",
                was.len(),
                now.len()
            ),
        );
    }
    true
}

fn compare_lines(before: &str, after: &str, c: &mut CollectorState, max_growth: f64) {
    let b = non_empty_lines(before);
    let a = non_empty_lines(after);
    if b.len() != a.len() {
        c.error(
            "line-count-changed",
            format!(
                "line count went from {} to {}. Keep one string per line",
                b.len(),
                a.len()
            ),
        );
        return;
    }
    for (i, (line, was)) in b.iter().enumerate() {
        compare_string_pair(&format!("line {line}"), was, &a[i].1, c, max_growth);
    }
}

pub(crate) fn format_check(
    result: &CheckResult,
    before: &str,
    after: &str,
    max: usize,
    strict: bool,
    gloss: bool,
) -> String {
    let mut lines = Vec::new();
    let head = if before.is_empty() && after.is_empty() {
        "(rewrite)".to_owned()
    } else {
        format!("{before} → {after}")
    };
    lines.push(format!(
        "{head}  [{} · {} · {}]",
        result.profile, result.level, result.format
    ));
    let verdict = if !result.ok {
        "FAIL"
    } else if result.warnings.is_empty() {
        "PASS"
    } else if strict {
        "FAIL under --strict"
    } else {
        "PASS with warnings"
    };
    lines.push(format!(
        "  {verdict}: {}, {}",
        counted(result.errors.len(), "error"),
        counted(result.warnings.len(), "warning")
    ));
    if result.identical {
        lines.push("  The two files are identical.".to_owned());
        return lines.join("\n");
    }
    if let Some(stats) = &result.stats {
        lines.push(format!(
            "  slop {} → {} ({} → {})   clarity {} → {} ({} → {})",
            js_number(stats.slop.before.0),
            js_number(stats.slop.after.0),
            stats.slop.before_band,
            stats.slop.after_band,
            js_number(stats.clarity.before.0),
            js_number(stats.clarity.after.0),
            stats.clarity.before_band,
            stats.clarity.after_band
        ));
        let even = match (&stats.burstiness.before_band, &stats.burstiness.after_band) {
            (Some(before), Some(after)) => format!(" ({before} → {after})"),
            _ => String::new(),
        };
        lines.push(format!(
            "  words {}   burstiness {} → {}{even}",
            change(stats.words.before, stats.words.after),
            js_number(stats.burstiness.before.0),
            js_number(stats.burstiness.after.0)
        ));
        if let Some(strings) = &stats.strings {
            lines.push(format!(
                "  strings: {} of {} changed",
                strings.changed, strings.total
            ));
        }
        lines.extend(format_changes(&stats.changes));
    }
    fn section(lines: &mut Vec<String>, label: &str, items: &[Issue], max: usize) {
        if items.is_empty() {
            return;
        }
        let mut groups: Vec<(&str, Vec<&Issue>)> = Vec::new();
        for item in items {
            match groups.iter_mut().find(|(code, _)| *code == item.code) {
                Some((_, list)) => list.push(item),
                None => groups.push((item.code.as_str(), vec![item])),
            }
        }
        for (code, group) in groups {
            let shown = if max > 0 {
                group.len().min(max.min(3))
            } else {
                group.len()
            };
            for item in group.iter().take(shown) {
                lines.push(format!("  {label} {code}: {}", item.message));
            }
            if group.len() > shown {
                let suffix = if max > 0 {
                    " (use --max 0 to list all)"
                } else {
                    ""
                };
                lines.push(format!(
                    "  {label} {code}: … {} more{suffix}",
                    group.len() - shown
                ));
            }
        }
    }
    section(&mut lines, "ERROR", &result.errors, max);
    section(&mut lines, "WARN ", &result.warnings, max);
    if !result.english {
        lines.push("  NOTE  the text does not look English, so the negation, hedge and absolute-word checks were skipped. Compare the meaning yourself.".to_owned());
    }
    if gloss && result.stats.is_some() {
        lines.extend(check_gloss());
    }
    let moved = result
        .stats
        .as_ref()
        .and_then(|stats| stats.changes.sentences.as_ref());
    if let Some(moved) = moved
        && before != "-"
        && after != "-"
        && moved.before as isize - moved.kept as isize + moved.added as isize > 0
    {
        lines.push(format!(
            "  see each changed sentence: 100x text diff {} {}",
            shell_word(before),
            shell_word(after)
        ));
    }
    lines.join("\n")
}

fn percentage(before: usize, after: usize) -> i64 {
    if before == 0 {
        return 0;
    }
    (((after as f64 - before as f64) / before as f64) * 100.0).round() as i64
}

fn change(before: usize, after: usize) -> String {
    let pct = percentage(before, after);
    format!(
        "{before} → {after} ({}{pct}%)",
        if pct > 0 { "+" } else { "" }
    )
}

fn format_changes(changes: &Changes) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(sentences) = &changes.sentences {
        let parts: Vec<(usize, &str)> = [
            (sentences.kept, "kept"),
            (sentences.reworded, "reworded"),
            (sentences.split, "split"),
            (sentences.merged, "joined"),
            (sentences.replaced, "replaced"),
            (sentences.cut, "cut"),
            (sentences.added, "added"),
            (sentences.extra, "short or split-off"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .collect();
        let shown: Vec<String> = parts
            .iter()
            .map(|(n, label)| format!("{n} {label}"))
            .collect();
        lines.push(format!(
            "  prose sentences {} → {}: {}",
            sentences.before,
            sentences.after,
            if shown.is_empty() {
                "none changed".to_owned()
            } else {
                shown.join(", ")
            }
        ));
    }
    if let Some(strings) = &changes.strings
        && (strings.shorter > 0 || strings.longer > 0)
    {
        lines.push(format!(
            "  strings: {} shorter, {} longer, {} the same length",
            strings.shorter,
            strings.longer,
            strings.changed - strings.shorter - strings.longer
        ));
    }
    let rules = |items: &[RuleDelta]| {
        let shown: Vec<String> = items
            .iter()
            .take(4)
            .map(|entry| format!("{} {} → {}", entry.rule, entry.before, entry.after))
            .collect();
        format!(
            "{}{}",
            shown.join(", "),
            if items.len() > 4 {
                format!(", +{} more", items.len() - 4)
            } else {
                String::new()
            }
        )
    };
    if !changes.tells.removed.is_empty() {
        lines.push(format!(
            "  tells removed: {}",
            rules(&changes.tells.removed)
        ));
    }
    if !changes.tells.added.is_empty() {
        lines.push(format!("  tells added: {}", rules(&changes.tells.added)));
    }
    if !changes.facts.is_empty() {
        lines.push(format!(
            "  facts kept: {}",
            changes
                .facts
                .iter()
                .map(|fact| format!("{} {} of {}", fact.label, fact.kept, fact.total))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    lines
}

fn check_gloss() -> Vec<String> {
    let limits = |bands: &[(f64, &str)]| {
        bands
            .iter()
            .enumerate()
            .map(|(i, (limit, name))| {
                if i == bands.len() - 1 {
                    format!("{name} above")
                } else {
                    format!("{name} to {}", js_number(*limit))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    vec![
        format!(
            "  slop: stock phrases and padding per 1,000 words ({})",
            limits(super::lint::SLOP_BANDS)
        ),
        format!(
            "  clarity: hard-to-read patterns per 1,000 words ({})",
            limits(super::lint::CLARITY_BANDS)
        ),
        format!(
            "  burstiness: how much sentence length varies. Under {} is even, and it is judged from {} sentences",
            js_number(EVEN_BELOW),
            BURSTINESS_MIN_SENTENCES
        ),
    ]
}

fn shell_word(path: &str) -> String {
    if path
        .chars()
        .all(|c| c.is_alphanumeric() || "@%+=:,./-".contains(c))
    {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(before: &str, after: &str, file: &str) -> CheckResult {
        check_rewrite(
            before,
            after,
            &CheckOptions {
                profile: None,
                level: None,
                format: None,
                file: Some(file.to_owned()),
                max_growth: None,
                ..Default::default()
            },
        )
    }

    fn same_json(result: &CheckResult, expected: &str) {
        let actual = serde_json::to_string_pretty(result).expect("json");
        assert_eq!(actual, expected.trim_end());
    }

    #[test]
    fn clean_rewrite_matches_upstream_and_passes() {
        let result = run(
            include_str!("fixtures/check_padded.md"),
            include_str!("fixtures/check_plain.md"),
            "check_padded.md",
        );
        same_json(&result, include_str!("fixtures/check_plain.json"));
        assert!(result.ok);
        assert!(result.errors.is_empty());
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn changed_number_fails_with_both_codes() {
        let result = run(
            include_str!("fixtures/check_padded.md"),
            include_str!("fixtures/check_sabotaged.md"),
            "check_padded.md",
        );
        same_json(&result, include_str!("fixtures/check_sabotaged.json"));
        assert!(!result.ok);
        let codes: Vec<&str> = result
            .errors
            .iter()
            .map(|issue| issue.code.as_str())
            .collect();
        assert_eq!(codes, vec!["number-missing", "number-added"]);
        assert!(
            result
                .warnings
                .iter()
                .any(|issue| issue.code == "negation-dropped")
        );
    }

    #[test]
    fn dropped_negation_warns_and_still_passes() {
        let result = run(
            include_str!("fixtures/check_negation_before.md"),
            include_str!("fixtures/check_negation_after.md"),
            "check_negation_before.md",
        );
        same_json(&result, include_str!("fixtures/check_negation.json"));
        assert!(result.ok);
        let codes: Vec<&str> = result
            .warnings
            .iter()
            .map(|issue| issue.code.as_str())
            .collect();
        assert_eq!(codes, vec!["negation-dropped", "modal-changed"]);
    }

    #[test]
    fn acronyms_are_case_sensitive_and_end_at_non_words() {
        let lost = run(
            "The API is fast.\n",
            "The api is fast.\n",
            "check_acronym.md",
        );
        assert!(
            lost.warnings
                .iter()
                .any(|issue| issue.code == "acronym-missing"),
            "{:?}",
            lost.warnings
                .iter()
                .map(|issue| issue.code.as_str())
                .collect::<Vec<_>>()
        );

        let kept = run(
            "Call the API_KEY once.\n",
            "Call the API_KEY once.\n",
            "check_acronym.md",
        );
        assert!(
            !kept
                .warnings
                .iter()
                .any(|issue| issue.code == "acronym-missing")
        );
    }

    #[test]
    fn token_uses_treats_non_ascii_letters_as_boundaries() {
        assert_eq!(token_uses("user_id字段", "user_id"), 1);
        let result = run(
            "Call user_id 字段 here.\n",
            "Call user_id字段 here.\n",
            "check_identifier.md",
        );
        assert!(
            !result
                .errors
                .iter()
                .any(|issue| issue.code == "identifier-missing")
        );
    }

    #[test]
    fn token_uses_ignores_an_empty_name() {
        assert_eq!(token_uses("abc def", ""), 0);
        assert_eq!(token_uses("abc def", "abc"), 1);
    }
}
