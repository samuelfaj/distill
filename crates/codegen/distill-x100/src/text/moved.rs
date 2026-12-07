// Modified for Distill by Samuel Fajreldines, 2026.
//! Facts that changed sentences or headings (upstream `lib/moved.mjs`).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use super::align::{BeforeStatus, content_stems};
use super::claims::SentenceReport;
use super::facts::{code_spans_of, identifiers_of, numbers_of, placeholders_of};
use super::markdown::{code_span_texts, parse_document};
use super::model::BlockType;
use super::strength::{RuleWords, rule_changes, rule_words_of, swapped_modals};
use super::voice::Collector;

fn regex(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).unwrap())
}

fn shorten(text: &str) -> String {
    if text.chars().count() > 70 {
        format!("{}…", text.chars().take(67).collect::<String>())
    } else {
        text.to_owned()
    }
}

fn quoted(values: &[String]) -> String {
    values
        .iter()
        .take(4)
        .map(|value| format!("\"{value}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---- units ----

const UNIT_GROUPS: &[(&str, &[&str])] = &[
    ("millisecond", &["ms", "millisecond", "milliseconds"]),
    ("second", &["s", "sec", "secs", "second", "seconds"]),
    ("minute", &["min", "mins", "minute", "minutes"]),
    ("hour", &["h", "hr", "hrs", "hour", "hours"]),
    ("day", &["day", "days"]),
    ("week", &["week", "weeks"]),
    ("month", &["month", "months"]),
    ("year", &["yr", "yrs", "year", "years"]),
    ("milligram", &["mg", "milligram", "milligrams"]),
    ("gram", &["g", "gram", "grams"]),
    (
        "kilogram",
        &["kg", "kgs", "kilo", "kilos", "kilogram", "kilograms"],
    ),
    ("pound", &["lb", "lbs", "pound", "pounds"]),
    ("ounce", &["oz", "ounce", "ounces"]),
    ("tonne", &["tonne", "tonnes", "ton", "tons"]),
    (
        "millimeter",
        &[
            "mm",
            "millimeter",
            "millimeters",
            "millimetre",
            "millimetres",
        ],
    ),
    (
        "centimeter",
        &[
            "cm",
            "centimeter",
            "centimeters",
            "centimetre",
            "centimetres",
        ],
    ),
    ("meter", &["m", "meter", "meters", "metre", "metres"]),
    (
        "kilometer",
        &["km", "kilometer", "kilometers", "kilometre", "kilometres"],
    ),
    ("inch", &["inch", "inches"]),
    ("foot", &["ft", "foot", "feet"]),
    ("yard", &["yd", "yds", "yard", "yards"]),
    ("mile", &["mi", "mile", "miles"]),
    ("byte", &["b", "byte", "bytes"]),
    ("kilobyte", &["kb", "kib", "kilobyte", "kilobytes"]),
    ("megabyte", &["mb", "mib", "megabyte", "megabytes"]),
    ("gigabyte", &["gb", "gib", "gigabyte", "gigabytes"]),
    ("terabyte", &["tb", "tib", "terabyte", "terabytes"]),
    ("celsius", &["°c", "celsius"]),
    ("fahrenheit", &["°f", "fahrenheit"]),
];

const RATE_UNITS: &[&str] = &[
    "millisecond",
    "second",
    "minute",
    "hour",
    "day",
    "week",
    "month",
    "year",
];

fn canonical(alias: &str) -> Option<&'static str> {
    UNIT_GROUPS
        .iter()
        .find(|(_, aliases)| aliases.contains(&alias))
        .map(|(unit, _)| *unit)
}

fn units_of(text: &str) -> Vec<String> {
    static AFTER: OnceLock<Regex> = OnceLock::new();
    static RATE: OnceLock<Regex> = OnceLock::new();
    if !text.contains(|c: char| c.is_ascii_digit()) {
        return Vec::new();
    }
    let after = regex(&AFTER, r"(?-u:\d)(?:[0-9,.]*(?-u:\d))?[ \t]?(°?[A-Za-z]+)");
    let rate = regex(
        &RATE,
        r"(?i)(?:(?-u:\b)per|(?-u:\b)each|(?-u:\b)every|(?-u:\b)a|(?-u:\b)an|/)[ \t]?([A-Za-z]+)",
    );
    let mut found = Vec::new();
    for caps in after.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        if text[whole.end()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        if let Some(unit) = canonical(&caps[1].to_lowercase()) {
            found.push(unit.to_owned());
        }
    }
    for caps in rate.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        if text[whole.end()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        if let Some(unit) = canonical(&caps[1].to_lowercase())
            && RATE_UNITS.contains(&unit)
        {
            found.push(format!("per {unit}"));
        }
    }
    found.sort();
    found
}

// ---- facts in a sentence ----

fn lower_case_words(texts: &[String]) -> HashSet<String> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let mut words = HashSet::new();
    for text in texts {
        for m in regex(&WORD, r"\p{Ll}[\p{L}'’]*").find_iter(text) {
            words.insert(m.as_str().to_lowercase());
        }
    }
    words
}

fn name_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(&RE, r"\p{Lu}\p{Ll}+|[A-Z]{2}[A-Z0-9]*")
}

fn facts_of(text: &str, lower: &HashSet<String>) -> Vec<String> {
    static URL: OnceLock<Regex> = OnceLock::new();
    static EMAIL: OnceLock<Regex> = OnceLock::new();
    static BRACES: OnceLock<Regex> = OnceLock::new();
    let url_re = regex(&URL, r#"https?://[^\s)\]>"'|]+"#);
    let email_re = regex(
        &EMAIL,
        r"[A-Za-z0-9_.+-]+@[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+",
    );
    let urls: Vec<String> = url_re
        .find_iter(text)
        .map(|m| {
            let mut url = m.as_str().to_owned();
            while let Some(last) = url.chars().last()
                && matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~')
            {
                url.pop();
            }
            url
        })
        .collect();
    let emails: Vec<String> = email_re
        .find_iter(text)
        .map(|m| m.as_str().to_owned())
        .collect();
    let plain = url_re.replace_all(text, " ");
    let plain = email_re.replace_all(&plain, " ");
    let plain = {
        let mut out = plain.into_owned();
        for (start, end) in code_spans_of(&out) {
            out.replace_range(start..end, &" ".repeat(end - start));
        }
        out
    };
    let plain = regex(&BRACES, r"\{[^{}\n]*\}|%(?-u:\d)*\$?[sdif@]").replace_all(&plain, " ");
    let mut names = Vec::new();
    for m in name_regex().find_iter(&plain) {
        let before = plain[..m.start()].chars().next_back();
        let after = plain[m.end()..].chars().next();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            || after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let word = m.as_str();
        if word == word.to_uppercase() || !lower.contains(&word.to_lowercase()) {
            names.push(word.to_owned());
        }
    }
    let mut found = numbers_of(
        &url_re.replace_all(&email_re.replace_all(text, " "), " "),
        false,
    );
    found.extend(code_span_texts(text));
    found.extend(placeholders_of(text, false));
    found.extend(urls);
    found.extend(emails);
    found.extend(identifiers_of(&plain, false));
    found.extend(names);
    found
}

fn tally(values: &[String]) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for value in values {
        match counts.iter_mut().find(|(key, _)| key == value) {
            Some((_, count)) => *count += 1,
            None => counts.push((value.clone(), 1)),
        }
    }
    counts
}

fn count_of(counts: &[(String, usize)], value: &str) -> usize {
    counts
        .iter()
        .find(|(key, _)| key == value)
        .map_or(0, |(_, count)| *count)
}

fn surplus(a: &[String], b: &[String]) -> Vec<String> {
    let mut have = tally(b);
    let mut extra = Vec::new();
    for value in a {
        if let Some((_, count)) = have.iter_mut().find(|(key, _)| key == value)
            && *count > 0
        {
            *count -= 1;
        } else {
            extra.push(value.clone());
        }
    }
    extra
}

// ---- groups ----

fn settled(status: BeforeStatus) -> bool {
    matches!(
        status,
        BeforeStatus::Kept | BeforeStatus::Reworded | BeforeStatus::Split | BeforeStatus::Merged
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Node {
    Before(usize),
    After(usize),
}

fn node_index(node: Node) -> usize {
    match node {
        Node::Before(i) => i,
        Node::After(j) => 1_000_000 + j,
    }
}

fn find_root(parent: &mut std::collections::HashMap<usize, usize>, node: usize) -> usize {
    let mut current = node;
    while parent.get(&current).copied() != Some(current) {
        let next = parent[&current];
        parent.insert(current, parent[&next]);
        current = next;
    }
    current
}

fn group_of(report: &SentenceReport) -> Vec<(Vec<usize>, Vec<usize>)> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut parent: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let add = |node: Node,
               nodes: &mut Vec<Node>,
               parent: &mut std::collections::HashMap<usize, usize>| {
        let key = node_index(node);
        parent.entry(key).or_insert_with(|| {
            nodes.push(node);
            key
        });
    };
    for (i, entry) in report.alignment.before.iter().enumerate() {
        if !settled(entry.status) || entry.to.is_empty() {
            continue;
        }
        add(Node::Before(i), &mut nodes, &mut parent);
        for j in &entry.to {
            add(Node::After(*j), &mut nodes, &mut parent);
            let left = find_root(&mut parent, node_index(Node::Before(i)));
            let right = find_root(&mut parent, node_index(Node::After(*j)));
            parent.insert(left, right);
        }
    }
    let mut found: Vec<(usize, Vec<usize>, Vec<usize>)> = Vec::new();
    for node in nodes {
        let root = find_root(&mut parent, node_index(node));
        let index = match found.iter().position(|(at, _, _)| *at == root) {
            Some(index) => index,
            None => {
                found.push((root, Vec::new(), Vec::new()));
                found.len() - 1
            }
        };
        match node {
            Node::Before(i) => found[index].1.push(i),
            Node::After(j) => found[index].2.push(j),
        }
    }
    found
        .into_iter()
        .map(|(_, before, after)| (before, after))
        .filter(|(before, after)| !before.is_empty() && !after.is_empty())
        .collect()
}

fn merge_rules(list: &[RuleWords]) -> RuleWords {
    RuleWords {
        modals: list.iter().flat_map(|rules| rules.modals.clone()).collect(),
        opposites: list
            .iter()
            .flat_map(|rules| rules.opposites.clone())
            .collect(),
    }
}

fn in_order(sentence: &str) -> Vec<String> {
    static VALUE: OnceLock<Regex> = OnceLock::new();
    regex(
        &VALUE,
        r"`[^`\n]*`|\{[^{}\n]*\}|%(?-u:\d)*\$?[sdif@]|(?-u:\d)+(?:[.,](?-u:\d)+)*",
    )
    .find_iter(sentence)
    .map(|m| m.as_str().replace(',', ""))
    .collect()
}

fn traded_places(report: &SentenceReport, collector: &mut dyn Collector) {
    for (i, entry) in report.alignment.before.iter().enumerate() {
        if entry.status != BeforeStatus::Kept || entry.to.len() != 1 {
            continue;
        }
        let was = in_order(&report.before[i].shown);
        let now = in_order(&report.after[entry.to[0]].shown);
        if was.len() < 2 || was.len() != now.len() {
            continue;
        }
        let unique: HashSet<&String> = was.iter().collect();
        if unique.len() < 2 {
            continue;
        }
        if was == now {
            continue;
        }
        let mut sorted_was = was.clone();
        let mut sorted_now = now.clone();
        sorted_was.sort();
        sorted_now.sort();
        if sorted_was != sorted_now {
            continue;
        }
        collector.error(
            "fact-moved",
            format!(
                "\"{}\" (line {}) writes {} in this order, and its rewrite writes {}. The values changed places",
                shorten(&report.before[i].shown),
                report.before[i].line,
                quoted(&was),
                quoted(&now)
            ),
        );
    }
}

fn modals_traded(report: &SentenceReport, collector: &mut dyn Collector) {
    for (i, entry) in report.alignment.before.iter().enumerate() {
        if !matches!(entry.status, BeforeStatus::Kept | BeforeStatus::Reworded)
            || entry.to.len() != 1
        {
            continue;
        }
        let was = rule_words_of(&report.before[i].shown);
        let now = rule_words_of(&report.after[entry.to[0]].shown);
        if let Some((was_words, now_words)) = swapped_modals(&was.modals, &now.modals) {
            collector.warn(
                "modal-changed",
                format!(
                    "\"{}\" (line {}) says {} in this order, and its rewrite says {}. The modals changed places, so a rule binds someone else now",
                    shorten(&report.before[i].shown),
                    report.before[i].line,
                    was_words,
                    now_words
                ),
            );
        }
    }
}

struct HeadingLine {
    text: String,
    line: usize,
}

fn headings_in(source: &str, file: Option<&str>) -> Vec<HeadingLine> {
    let line_paragraphs = !file.is_some_and(|file| {
        let lower = file.to_lowercase();
        super::profiles::PROSE_EXTENSIONS
            .iter()
            .any(|extension| lower.ends_with(extension))
    }) && super::markdown::lines_are_paragraphs(source);
    parse_document(source, line_paragraphs)
        .into_iter()
        .filter(|block| block.kind == BlockType::Heading && !block.raw.trim().is_empty())
        .map(|block| HeadingLine {
            text: block.raw.trim().to_owned(),
            line: block.locate(0),
        })
        .collect()
}

fn heading_stems(text: &str) -> super::align::Stems {
    let ranges = super::markdown::code_spans(text);
    let mut replaced = String::new();
    let mut cursor = 0usize;
    for (start, end) in ranges {
        replaced.push_str(&text[cursor..start]);
        replaced.push_str(" CODE ");
        cursor = end;
    }
    replaced.push_str(&text[cursor..]);
    content_stems(&replaced)
}

fn pair_headings(before: &[String], after: &[String], minimum: f64) -> Vec<(usize, usize)> {
    let stems_before: Vec<super::align::Stems> =
        before.iter().map(|text| heading_stems(text)).collect();
    let stems_after: Vec<super::align::Stems> =
        after.iter().map(|text| heading_stems(text)).collect();
    let mut candidates: Vec<(usize, usize, f64)> = Vec::new();
    for (i, was) in stems_before.iter().enumerate() {
        for (j, now) in stems_after.iter().enumerate() {
            let shared = was.iter().filter(|stem| now.contains(stem)).count();
            let smaller = was.len().min(now.len());
            let score = if smaller > 0 {
                shared as f64 / smaller as f64
            } else if i == j {
                1.0
            } else {
                0.0
            };
            if score >= minimum {
                candidates.push((i, j, score));
            }
        }
    }
    candidates.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                (a.0 as isize - a.1 as isize)
                    .abs()
                    .cmp(&(b.0 as isize - b.1 as isize).abs()),
            )
            .then(a.0.cmp(&b.0))
    });
    let mut used_before = HashSet::new();
    let mut used_after = HashSet::new();
    let mut pairs = Vec::new();
    for (i, j, _) in candidates {
        if used_before.contains(&i) || used_after.contains(&j) {
            continue;
        }
        used_before.insert(i);
        used_after.insert(j);
        pairs.push((i, j));
    }
    pairs
}

fn pair_by_place(
    before_len: usize,
    after_len: usize,
    pairs: Vec<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let rest_before: Vec<usize> = (0..before_len)
        .filter(|i| !pairs.iter().any(|(before, _)| before == i))
        .collect();
    let rest_after: Vec<usize> = (0..after_len)
        .filter(|j| !pairs.iter().any(|(_, after)| after == j))
        .collect();
    if rest_before.len() != rest_after.len() {
        return pairs;
    }
    let mut found = pairs;
    for (k, i) in rest_before.into_iter().enumerate() {
        found.push((i, rest_after[k]));
    }
    found
}

fn section_of(headings: &[HeadingLine], line: usize) -> isize {
    let mut section = -1isize;
    for (k, heading) in headings.iter().enumerate() {
        if heading.line < line {
            section = k as isize;
        }
    }
    section
}

fn longest_rise(values: &[usize]) -> HashSet<usize> {
    let mut tails: Vec<usize> = Vec::new();
    let mut before: Vec<isize> = vec![-1; values.len()];
    for (i, &value) in values.iter().enumerate() {
        let mut low = 0usize;
        let mut high = tails.len();
        while low < high {
            let mid = (low + high) >> 1;
            if values[tails[mid]] <= value {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low > 0 {
            before[i] = tails[low - 1] as isize;
        }
        if low == tails.len() {
            tails.push(i);
        } else {
            tails[low] = i;
        }
    }
    let mut keep = HashSet::new();
    let mut k = tails.last().map_or(-1isize, |last| *last as isize);
    while k != -1 {
        keep.insert(k as usize);
        k = before[k as usize];
    }
    keep
}

fn norm(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn sentences_moved(
    report: &SentenceReport,
    collector: &mut dyn Collector,
    before_headings: &[HeadingLine],
    after_headings: &[HeadingLine],
    paired: &[(usize, usize)],
) {
    use std::collections::HashMap;
    let after_map: HashMap<isize, isize> = paired
        .iter()
        .map(|(i, j)| (*i as isize, *j as isize))
        .chain(std::iter::once((-1, -1)))
        .collect();
    let origin: HashMap<isize, isize> = paired
        .iter()
        .map(|(i, j)| (*j as isize, *i as isize))
        .chain(std::iter::once((-1, -1)))
        .collect();
    let mut stayed: Vec<(usize, usize)> = Vec::new();
    for (i, entry) in report.alignment.before.iter().enumerate() {
        if !matches!(entry.status, BeforeStatus::Kept | BeforeStatus::Reworded)
            || entry.to.len() != 1
        {
            continue;
        }
        let j = entry.to[0];
        let from = section_of(before_headings, report.before[i].line);
        let to = section_of(after_headings, report.after[j].line);
        let home = origin.get(&to).copied();
        if after_map.contains_key(&from)
            && let Some(home) = home
            && home != from
        {
            let twin = report.after.iter().enumerate().any(|(k, sentence)| {
                k != j
                    && norm(&sentence.text) == norm(&report.before[i].text)
                    && section_of(after_headings, sentence.line) == after_map[&from]
            });
            if twin {
                continue;
            }
            let name = |list: &[HeadingLine], at: isize| {
                if at == -1 {
                    "the text before the first heading".to_owned()
                } else {
                    format!("the heading \"{}\"", shorten(&list[at as usize].text))
                }
            };
            collector.error(
                "sentence-moved",
                format!(
                    "\"{}\" (line {}) stood under {} and now stands under {}. Moving a sentence changes what both sections say. Put it back, or tell the owner that the rewrite moved it",
                    shorten(&report.before[i].shown),
                    report.before[i].line,
                    name(before_headings, from),
                    name(after_headings, to)
                ),
            );
            continue;
        }
        stayed.push((i, j));
    }
    if stayed.is_empty() {
        return;
    }
    let rising = longest_rise(&stayed.iter().map(|(_, j)| *j).collect::<Vec<_>>());
    let displaced: Vec<(usize, usize)> = stayed
        .iter()
        .enumerate()
        .filter(|(k, _)| !rising.contains(k))
        .map(|(_, pair)| *pair)
        .collect();
    if displaced.is_empty() {
        return;
    }
    let first = displaced[0];
    let anchor = stayed
        .iter()
        .enumerate()
        .find(|(k, pair)| rising.contains(k) && (pair.0 > first.0) == (pair.1 < first.1))
        .map(|(_, pair)| *pair);
    let was = &report.before[first.0];
    let against = anchor.map_or_else(String::new, |anchor| {
        format!(
            ", and the sentence \"{}\" (line {}) now comes {} it",
            shorten(&report.before[anchor.0].shown),
            report.before[anchor.0].line,
            if anchor.0 > first.0 {
                "before"
            } else {
                "after"
            }
        )
    });
    collector.warn(
        "sentence-order",
        format!(
            "{} sentence{} changed order: \"{}\" (line {}) comes in another place in the rewrite{}. Where order carries meaning, such as steps, check that it still reads right",
            displaced.len(),
            if displaced.len() == 1 { "" } else { "s" },
            shorten(&was.shown),
            was.line,
            against
        ),
    );
}

pub(crate) fn moved_facts(
    report: &SentenceReport,
    collector: &mut dyn Collector,
    before_source: &str,
    after_source: &str,
    file: Option<&str>,
) {
    traded_places(report, collector);
    modals_traded(report, collector);
    let found_before = headings_in(before_source, file);
    let found_after = headings_in(after_source, file);
    let headings_before: Vec<String> = found_before
        .iter()
        .map(|heading| heading.text.clone())
        .collect();
    let headings_after: Vec<String> = found_after
        .iter()
        .map(|heading| heading.text.clone())
        .collect();
    let lower = lower_case_words(
        &report
            .before
            .iter()
            .chain(report.after.iter())
            .map(|sentence| sentence.shown.clone())
            .chain(headings_before.iter().cloned())
            .chain(headings_after.iter().cloned())
            .collect::<Vec<_>>(),
    );
    let facts_before: Vec<Vec<String>> = report
        .before
        .iter()
        .map(|sentence| facts_of(&sentence.shown, &lower))
        .collect();
    let facts_after: Vec<Vec<String>> = report
        .after
        .iter()
        .map(|sentence| facts_of(&sentence.shown, &lower))
        .collect();
    let heading_facts_before: Vec<Vec<String>> = headings_before
        .iter()
        .map(|text| facts_of(text, &lower))
        .collect();
    let heading_facts_after: Vec<Vec<String>> = headings_after
        .iter()
        .map(|text| facts_of(text, &lower))
        .collect();
    let in_rewrite = tally(
        &facts_after
            .iter()
            .chain(heading_facts_after.iter())
            .flatten()
            .cloned()
            .collect::<Vec<_>>(),
    );
    let in_original = tally(
        &facts_before
            .iter()
            .chain(heading_facts_before.iter())
            .flatten()
            .cloned()
            .collect::<Vec<_>>(),
    );

    struct Unit {
        had: Vec<String>,
        has: Vec<String>,
        had_units: Vec<String>,
        has_units: Vec<String>,
        had_rules: RuleWords,
        has_rules: RuleWords,
        location: String,
    }
    let mut units: Vec<Unit> = Vec::new();
    for (before_group, after_group) in group_of(report) {
        units.push(Unit {
            had: before_group
                .iter()
                .flat_map(|i| facts_before[*i].clone())
                .collect(),
            has: after_group
                .iter()
                .flat_map(|j| facts_after[*j].clone())
                .collect(),
            had_units: before_group
                .iter()
                .flat_map(|i| units_of(&report.before[*i].shown))
                .collect(),
            has_units: after_group
                .iter()
                .flat_map(|j| units_of(&report.after[*j].shown))
                .collect(),
            had_rules: merge_rules(
                &before_group
                    .iter()
                    .map(|i| rule_words_of(&report.before[*i].shown))
                    .collect::<Vec<_>>(),
            ),
            has_rules: merge_rules(
                &after_group
                    .iter()
                    .map(|j| rule_words_of(&report.after[*j].shown))
                    .collect::<Vec<_>>(),
            ),
            location: format!(
                "\"{}\" (line {})",
                shorten(&report.before[before_group[0]].shown),
                report.before[before_group[0]].line
            ),
        });
    }
    let paired = pair_headings(&headings_before, &headings_after, 0.5);
    for (i, j) in &paired {
        units.push(Unit {
            had: heading_facts_before[*i].clone(),
            has: heading_facts_after[*j].clone(),
            had_units: units_of(&headings_before[*i]),
            has_units: units_of(&headings_after[*j]),
            had_rules: rule_words_of(&headings_before[*i]),
            has_rules: rule_words_of(&headings_after[*j]),
            location: format!("the heading \"{}\"", shorten(&headings_before[*i])),
        });
    }

    for unit in &units {
        let gone: Vec<String> = surplus(&unit.had, &unit.has)
            .into_iter()
            .filter(|value| count_of(&in_rewrite, value) > 0)
            .collect();
        let arrived: Vec<String> = surplus(&unit.has, &unit.had)
            .into_iter()
            .filter(|value| count_of(&in_original, value) > 0)
            .collect();
        if !gone.is_empty() && !arrived.is_empty() {
            collector.error(
                "fact-moved",
                format!(
                    "a number, name, code span, placeholder, URL or email changed place: {} had {}, and its rewrite has {} instead. Both are still in the text, so a count over the whole text cannot see it",
                    unit.location,
                    quoted(&gone),
                    quoted(&arrived)
                ),
            );
        }
        let lost_units = surplus(&unit.had_units, &unit.has_units);
        let new_units = surplus(&unit.has_units, &unit.had_units);
        if !lost_units.is_empty() && !new_units.is_empty() {
            collector.warn(
                "unit-changed",
                format!(
                    "the unit of a quantity changed: {} had {}, and its rewrite has {}. Check that the quantity still means the same",
                    unit.location,
                    quoted(&lost_units),
                    quoted(&new_units)
                ),
            );
        }
        rule_changes(&unit.had_rules, &unit.has_rules, collector, &unit.location);
    }
    let paired_all = pair_by_place(
        found_before.len(),
        found_after.len(),
        pair_headings(&headings_before, &headings_after, 0.8),
    );
    sentences_moved(report, collector, &found_before, &found_after, &paired_all);
}
