// Modified for Distill by Samuel Fajreldines, 2026.
//! Linting a text: units, findings, metrics and the report (upstream `lib/lint.mjs`).

use std::sync::OnceLock;

use regex::Regex;

use super::markdown::{lines_are_paragraphs, parse_document};
use super::model::{
    Block, Finding, GuessedUi, Metrics, Num, Report, RuleCount, Scores, Totals, Worst,
};
use super::profiles::{
    PROSE_EXTENSIONS, SentenceLimits, infer_profile, profile, sentence_limits, structured_format,
};
use super::rules::{RULES, RuleCtx, applies_at, block_matches, detect};
use super::text::{
    count_syllables, count_words, is_latin_script, mean, readability, round, stdev, tokenize,
};

pub const SCORE_FLOOR_WORDS: f64 = 300.0;
pub const NOT_ENGLISH: &str = "not English";
pub const EVEN_BELOW: f64 = 0.3;
pub const BURSTINESS_MIN_SENTENCES: usize = 10;
const GRADE_MIN_WORDS: f64 = 30.0;
const GUESS_NOTE_WORDS: usize = 8;

#[derive(Default)]
pub struct LintOptions {
    pub profile: Option<String>,
    pub level: Option<String>,
    pub format: Option<String>,
    pub file: Option<String>,
    pub all_strings: bool,
    pub column: Option<String>,
}

pub fn band(score: f64, bands: &[(f64, &'static str)]) -> &'static str {
    bands
        .iter()
        .find(|(limit, _)| score <= *limit)
        .map(|(_, name)| *name)
        .unwrap_or(bands[bands.len() - 1].1)
}

pub const SLOP_BANDS: &[(f64, &str)] = &[
    (3.0, "clean"),
    (8.0, "light"),
    (18.0, "heavy"),
    (f64::INFINITY, "severe"),
];
pub const CLARITY_BANDS: &[(f64, &str)] =
    &[(15.0, "clear"), (35.0, "fair"), (f64::INFINITY, "dense")];

pub fn lint_source(source: &str, options: &LintOptions) -> Result<Report, String> {
    let level = options
        .level
        .clone()
        .unwrap_or_else(|| "standard".to_owned());
    let requested = options.profile.clone().unwrap_or_else(|| "auto".to_owned());
    let profile_name = if requested == "auto" {
        infer_profile(options.file.as_deref(), source, options.format.as_deref())
    } else {
        requested.as_str()
    }
    .to_owned();
    let format = choose_format(
        options.file.as_deref(),
        &profile_name,
        options.format.as_deref(),
        source,
    );
    let all = build_units(source, &format, options)?;
    let units: Vec<Block> = all
        .iter()
        .filter(|unit| is_latin_script(&unit.text))
        .cloned()
        .collect();
    let joined = all
        .iter()
        .map(|unit| unit.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let english = looks_english(&joined);
    let left_out = all.len() as f64 - units.len() as f64;
    let config = profile(&profile_name).expect("known profile");
    let limits = SentenceLimits {
        instruction: sentence_limits(&profile_name, &level, "instruction"),
        description: sentence_limits(&profile_name, &level, "description"),
    };
    let mut report = analyze_units(
        &units,
        &profile_name,
        &level,
        options.file.clone(),
        &format,
        requested == "auto",
        english,
        left_out,
        &limits,
        &config,
    );
    let kind = source_kind(options.file.as_deref(), source);
    report.source_kind = if kind == Some("code") || !english {
        kind.map(str::to_owned)
    } else {
        None
    };
    report.guessed_ui = if requested == "auto" && profile_name == "ui" && format == "lines" {
        let longest = units
            .iter()
            .map(|unit| count_words(&unit.text))
            .max()
            .unwrap_or(0);
        if longest < GUESS_NOTE_WORDS {
            None
        } else {
            Some(GuessedUi {
                longest: Num(longest as f64),
            })
        }
    } else {
        None
    };
    Ok(report)
}

fn build_units(source: &str, format: &str, options: &LintOptions) -> Result<Vec<Block>, String> {
    if super::structured::is_entry_format(format) {
        let entries =
            super::structured::parse_structured(source, format, options.column.as_deref())?;
        let chosen = if options.all_strings {
            entries
        } else {
            entries
                .into_iter()
                .filter(|entry| {
                    !entry.locked && super::json_source::looks_translatable(&entry.text)
                })
                .collect()
        };
        return Ok(chosen
            .into_iter()
            .map(|entry| super::markdown::string_unit(&entry.text, entry.line, Some(entry.key)))
            .collect());
    }
    if format == "lines" {
        Ok(super::markdown::line_units(source))
    } else {
        let file_is_prose = options.file.as_deref().is_some_and(prose_extension);
        let line_paragraphs = !file_is_prose && lines_are_paragraphs(source);
        Ok(parse_document(source, line_paragraphs))
    }
}

fn prose_extension(file: &str) -> bool {
    let lower = file.to_lowercase();
    PROSE_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(extension))
}

pub(crate) fn choose_format(
    file: Option<&str>,
    profile: &str,
    requested: Option<&str>,
    source: &str,
) -> String {
    if let Some(requested) = requested
        && requested != "auto"
    {
        return requested.to_owned();
    }
    if let Some(format) = structured_format(file, source) {
        return format.to_owned();
    }
    if file.is_some_and(prose_extension) {
        return "prose".to_owned();
    }
    if profile == "ui" {
        "lines".to_owned()
    } else {
        "prose".to_owned()
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_units(
    units: &[Block],
    profile_name: &str,
    level: &str,
    file: Option<String>,
    format: &str,
    inferred: bool,
    english: bool,
    left_out: f64,
    limits: &SentenceLimits,
    config: &super::profiles::ProfileConfig,
) -> Report {
    let doc_blocks = units;
    let mut findings = Vec::new();
    for rule in RULES {
        if !applies_at(rule, profile_name, level) {
            continue;
        }
        let multiplier = config.weights.get(rule.id).copied().unwrap_or(1.0);
        if multiplier == 0.0 {
            continue;
        }
        if rule.scope == super::rules::Scope::Doc {
            let ctx = RuleCtx {
                blocks: units,
                profile: profile_name,
                limits,
                config,
                block: None,
            };
            for hit in detect(rule, &ctx) {
                findings.push(make_finding(rule, &hit, multiplier, None));
            }
            continue;
        }
        for block in units {
            if !block_matches(rule, block) {
                continue;
            }
            let ctx = RuleCtx {
                blocks: units,
                profile: profile_name,
                limits,
                config,
                block: Some(block),
            };
            for hit in detect(rule, &ctx) {
                findings.push(make_finding(rule, &hit, multiplier, Some(block)));
            }
        }
    }
    findings.sort_by(|a, b| {
        a.line
            .0
            .partial_cmp(&b.line.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let metrics = compute_metrics(units, english);
    let slop = score_of(&findings, "slop", metrics.words.0);
    let clarity = score_of(&findings, "clarity", metrics.words.0);
    let by_rule = summarize_by_rule(&findings);
    let worst = if format == "prose" {
        Vec::new()
    } else {
        worst_units(&findings, 12)
    };
    let _ = &doc_blocks;
    Report {
        file,
        format: format.to_owned(),
        profile: profile_name.to_owned(),
        profile_inferred: inferred,
        level: level.to_owned(),
        english,
        left_out: Num(left_out),
        metrics,
        scores: Scores {
            slop: Num(slop.per_thousand),
            slop_band: if english {
                band(slop.per_thousand, SLOP_BANDS).to_owned()
            } else {
                NOT_ENGLISH.to_owned()
            },
            clarity: Num(clarity.per_thousand),
            clarity_band: if english {
                band(clarity.per_thousand, CLARITY_BANDS).to_owned()
            } else {
                NOT_ENGLISH.to_owned()
            },
        },
        totals: Totals {
            slop_weight: Num(slop.total),
            clarity_weight: Num(clarity.total),
            findings: Num(findings.len() as f64),
        },
        by_rule,
        findings,
        worst,
        source_kind: None,
        guessed_ui: None,
    }
}

fn make_finding(
    rule: &super::rules::Rule,
    hit: &super::model::Hit,
    multiplier: f64,
    block: Option<&Block>,
) -> Finding {
    let quoted = if hit.quote.is_none() {
        block.map(|block| super::rules::quote_for(block, hit))
    } else {
        None
    };
    let line = hit
        .line
        .unwrap_or_else(|| block.map_or(1, |block| block.locate(hit.index)));
    let quote = hit
        .quote
        .clone()
        .or_else(|| quoted.as_ref().map(|(quote, _)| quote.clone()))
        .unwrap_or_default();
    let weight = round(hit.weight.unwrap_or(rule.weight) * multiplier, 2);
    let shown = quoted.as_ref().and_then(|(quote, shown)| {
        if shown != quote {
            Some(shown.clone())
        } else {
            None
        }
    });
    Finding {
        rule: rule.id.to_owned(),
        kind: rule.kind.to_owned(),
        group: rule.group.to_owned(),
        line: Num(line as f64),
        quote,
        weight: Num(weight),
        shown,
        matched: if hit.text.is_empty() {
            None
        } else {
            Some(hit.text.clone())
        },
        note: hit.note.clone(),
        key: block.and_then(|block| block.key.clone()),
    }
}

struct Score {
    total: f64,
    per_thousand: f64,
}

fn score_of(findings: &[Finding], kind: &str, words: f64) -> Score {
    let total: f64 = findings
        .iter()
        .filter(|finding| finding.kind == kind)
        .map(|finding| finding.weight.0)
        .sum();
    let per_thousand = round((total / words.max(SCORE_FLOOR_WORDS)) * 1000.0, 1);
    Score {
        total: round(total, 2),
        per_thousand,
    }
}

fn summarize_by_rule(findings: &[Finding]) -> Vec<RuleCount> {
    let mut entries: Vec<(String, String, usize, f64)> = Vec::new();
    for finding in findings {
        if let Some(entry) = entries.iter_mut().find(|entry| entry.0 == finding.rule) {
            entry.2 += 1;
            entry.3 = round(entry.3 + finding.weight.0, 2);
        } else {
            entries.push((
                finding.rule.clone(),
                finding.kind.clone(),
                1,
                round(finding.weight.0, 2),
            ));
        }
    }
    entries.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
    entries
        .into_iter()
        .map(|(rule, kind, count, weight)| RuleCount {
            rule,
            kind,
            count: Num(count as f64),
            weight: Num(weight),
        })
        .collect()
}

fn worst_units(findings: &[Finding], limit: usize) -> Vec<Worst> {
    let mut entries: Vec<(usize, Option<String>, f64, Vec<String>)> = Vec::new();
    for finding in findings {
        let line = finding.line.0 as usize;
        if let Some(entry) = entries.iter_mut().find(|entry| entry.0 == line) {
            entry.2 += finding.weight.0;
            if !entry.3.contains(&finding.rule) {
                entry.3.push(finding.rule.clone());
            }
        } else {
            entries.push((
                line,
                finding.key.clone(),
                finding.weight.0,
                vec![finding.rule.clone()],
            ));
        }
    }
    entries.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    entries
        .into_iter()
        .take(limit)
        .map(|(line, key, weight, rules)| Worst {
            line: Num(line as f64),
            key,
            weight: Num(round(weight, 2)),
            rules,
        })
        .collect()
}

fn compute_metrics(units: &[Block], _english: bool) -> Metrics {
    let prose: Vec<&Block> = units.iter().filter(|unit| unit.is_prose()).collect();
    let words: f64 = units
        .iter()
        .map(|unit| count_words(&unit.text) as f64)
        .sum();
    let counts: Vec<usize> = prose
        .iter()
        .flat_map(|unit| unit.spans.iter().map(|span| count_words(&span.text)))
        .collect();
    let syllables: usize = units
        .iter()
        .map(|unit| {
            tokenize(&unit.text)
                .iter()
                .map(|token| count_syllables(token))
                .sum::<usize>()
        })
        .sum();
    let mean_length = mean(&counts);
    let spread = stdev(&counts);
    let (grade, ease) = readability(words, counts.len() as f64, syllables as f64);
    let english = _english && words >= GRADE_MIN_WORDS;
    Metrics {
        words: Num(words),
        sentences: Num(counts.len() as f64),
        mean_sentence: Num(round(mean_length, 1)),
        stdev_sentence: Num(round(spread, 1)),
        burstiness: Num(if mean_length != 0.0 {
            round(spread / mean_length, 2)
        } else {
            0.0
        }),
        grade: english.then_some(Num(grade)),
        ease: english.then_some(Num(ease)),
    }
}

fn markup_file(file: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)\.(?:html?|xhtml|vue|svelte|astro|php)$").unwrap());
    re.is_match(file)
}

fn code_file(file: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)\.(?:css|scss|sass|less|[cm]?[jt]sx?|py|rb|go|rs|java|kt|swift|cs|c|cc|cpp|h|hpp|sh)$")
            .unwrap()
    });
    re.is_match(file)
}

fn source_kind(file: Option<&str>, source: &str) -> Option<&'static str> {
    static HTML_START: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static CODE_LIKE: OnceLock<Regex> = OnceLock::new();
    if file.is_some_and(markup_file) {
        return Some("markup");
    }
    if file.is_some_and(code_file) {
        return Some("code");
    }
    let html_start =
        HTML_START.get_or_init(|| Regex::new(r"(?i)^\s*(?:<!doctype html|<html[\s>])").unwrap());
    let tag = TAG.get_or_init(|| Regex::new(r"(?i)</?[a-z][a-z0-9-]*(?:\s[^<>]*)?>").unwrap());
    if html_start.is_match(source) || tag.find_iter(source).count() >= 8 {
        return Some("markup");
    }
    let lines: Vec<&str> = source
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .collect();
    let code_like = CODE_LIKE.get_or_init(|| Regex::new(r"[{};]\s*$").unwrap());
    let count = lines.iter().filter(|line| code_like.is_match(line)).count();
    if lines.len() >= 8 && count as f64 / lines.len() as f64 > 0.3 {
        Some("code")
    } else {
        None
    }
}

const ENGLISH_MARKERS: &[&str] = &[
    "the", "and", "you", "your", "are", "were", "is", "to", "of", "it", "for", "this", "that",
    "with", "be", "not", "cannot", "can", "we", "our", "if", "have", "has", "they", "their", "but",
    "from", "will", "would", "should", "could", "may", "what", "which", "when", "there", "here",
    "how", "about", "into", "more", "all", "any", "just", "never", "always", "without",
];

const FOREIGN_MARKERS: &[&str] = &[
    "de", "el", "al", "un", "que", "una", "para", "por", "como", "pero", "muy", "tu", "tus", "sus",
    "mis", "nuestro", "nuestra", "esta", "este", "der", "das", "und", "nicht", "ist", "ein",
    "eine", "mit", "für", "auf", "zu", "dem", "von", "sie", "wir", "ich", "auch", "sich", "oder",
    "aber", "wie", "wird", "les", "des", "une", "et", "dans", "avec", "vous", "nous", "qui",
    "cette", "sont", "votre", "vos", "não", "uma", "dos", "você", "seu", "sua", "mais", "il",
    "gli", "che", "di", "sono", "della", "nel", "più", "questo", "het", "een", "niet", "voor",
    "zijn", "dat", "maar", "ook",
];

const BORROWED: &[&str] = &[
    "café",
    "résumé",
    "naïve",
    "fiancé",
    "fiancée",
    "déjà",
    "façade",
    "jalapeño",
    "piñata",
    "touché",
    "cliché",
    "entrée",
    "señor",
    "über",
    "crème",
    "brûlée",
    "pokémon",
    "beyoncé",
    "zoë",
    "noël",
    "doppelgänger",
    "smörgåsbord",
];

fn accented(word: &str) -> bool {
    word.chars().any(|c| "áéíóúñüöäßçãõàèìòùâêîôûœ".contains(c))
}

pub fn looks_english(text: &str) -> bool {
    if !is_latin_script(text) {
        return false;
    }
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"\p{L}[\p{L}'’]*").unwrap());
    let lower = text.to_lowercase();
    let words: Vec<&str> = word.find_iter(&lower).map(|m| m.as_str()).collect();
    let english = words
        .iter()
        .filter(|word| ENGLISH_MARKERS.contains(word))
        .count();
    let foreign = words
        .iter()
        .filter(|word| {
            FOREIGN_MARKERS.contains(word) || (accented(word) && !BORROWED.contains(word))
        })
        .count();
    if words.len() >= 25 {
        return english as f64 / words.len() as f64 >= 0.08
            || foreign as f64 / (words.len() as f64) < 0.04;
    }
    foreign <= english
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(profile: &str, file: &str) -> LintOptions {
        LintOptions {
            profile: Some(profile.to_owned()),
            level: None,
            format: None,
            file: Some(file.to_owned()),
            ..Default::default()
        }
    }

    fn check(source: &str, expected: &str, options: &LintOptions) {
        let report = lint_source(source, options).expect("lint");
        let actual = serde_json::to_string_pretty(&report).expect("json");
        assert_eq!(actual, expected.trim_end());
    }

    #[test]
    fn fixture_docs_matches_upstream() {
        check(
            include_str!("fixtures/docs.md"),
            include_str!("fixtures/docs.json"),
            &options("docs", "docs.md"),
        );
    }

    #[test]
    fn fixture_padded_demo_matches_upstream() {
        check(
            include_str!("fixtures/padded.demo"),
            include_str!("fixtures/padded.json"),
            &options("docs", "padded.demo"),
        );
    }

    fn structured(source: &str, expected: &str, file: &str) {
        let report = lint_source(
            source,
            &LintOptions {
                file: Some(file.to_owned()),
                ..Default::default()
            },
        )
        .expect("lint");
        let actual = serde_json::to_string_pretty(&report).expect("json");
        assert_eq!(actual, expected.trim_end());
    }

    #[test]
    fn fixture_structured_json_matches_upstream() {
        structured(
            include_str!("fixtures/structured_ui.json"),
            include_str!("fixtures/structured_ui_report.json"),
            "structured_ui.json",
        );
    }

    #[test]
    fn fixture_structured_csv_matches_upstream() {
        structured(
            include_str!("fixtures/structured_strings.csv"),
            include_str!("fixtures/structured_strings_report.json"),
            "structured_strings.csv",
        );
    }

    #[test]
    fn fixture_structured_android_matches_upstream() {
        structured(
            include_str!("fixtures/structured_android.xml"),
            include_str!("fixtures/structured_android_report.json"),
            "structured_android.xml",
        );
    }

    #[test]
    fn fixture_ui_lines_matches_upstream() {
        check(
            include_str!("fixtures/ui.txt"),
            include_str!("fixtures/ui.json"),
            &options("ui", "ui.txt"),
        );
    }
}
