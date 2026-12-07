// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text claims` and `100x text diff`: what a rewrite did to each sentence.

use std::collections::HashSet;

use serde::Serialize;

use super::align::BeforeStatus;
use super::claims::{
    Sentence, SentenceReport, claim_tags, claimed_after, compare_sentences, nearby_after,
    prose_sentences,
};
use super::lint::{LintOptions, lint_source};
use super::report::counted;
use super::{check_stdin_twice, parse_command, pick, read_source_in};
use crate::{CmdResult, Ctx, Fail};

const CLAIMS_HELP: &str = r#"100x text claims: List a text's sentences as a checklist, or what a rewrite cut, replaced or added.

Usage
  100x text claims <file>
  100x text claims <before> <after>

Options
  --profile <name>    marks the stock phrases that were cut (two files only)
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text claims old.md new.md

Reports and exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const DIFF_HELP: &str = r#"100x text diff: Show every sentence a rewrite changed, side by side.

Usage
  100x text diff <before> <after>

Options
  --profile <name>    marks the stock phrases that were cut
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text diff old.md new.md

Reports and exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const CUT_BESIDE: &str = "cut, the rewrite has a sentence in its place";

#[derive(Serialize)]
struct LedgerEntry<'a> {
    text: &'a str,
    shown: &'a str,
    line: usize,
    tags: Vec<&'static str>,
}

#[derive(Serialize)]
struct AfterSentence<'a> {
    text: &'a str,
    shown: &'a str,
    line: usize,
}

impl<'a> From<&'a Sentence> for AfterSentence<'a> {
    fn from(sentence: &'a Sentence) -> Self {
        Self {
            text: &sentence.text,
            shown: &sentence.shown,
            line: sentence.line,
        }
    }
}

#[derive(Serialize)]
struct SentenceJson<'a> {
    text: &'a str,
    shown: &'a str,
    line: usize,
    stock: bool,
}

impl<'a> From<&'a Sentence> for SentenceJson<'a> {
    fn from(sentence: &'a Sentence) -> Self {
        Self {
            text: &sentence.text,
            shown: &sentence.shown,
            line: sentence.line,
            stock: sentence.stock,
        }
    }
}

#[derive(Serialize)]
struct CountsJson {
    kept: usize,
    reworded: usize,
    split: usize,
    merged: usize,
    replaced: usize,
    cut: usize,
    added: usize,
}

fn counts(report: &SentenceReport) -> CountsJson {
    let counts = &report.alignment.counts;
    CountsJson {
        kept: counts.kept,
        reworded: counts.reworded,
        split: counts.split,
        merged: counts.merged,
        replaced: counts.replaced,
        cut: counts.cut,
        added: counts.added,
    }
}

#[derive(Serialize)]
struct CutJson<'a> {
    text: &'a str,
    shown: &'a str,
    line: usize,
    stock: bool,
    tags: Vec<&'static str>,
    nearby: Vec<AfterSentence<'a>>,
}

#[derive(Serialize)]
struct ReplacedJson<'a> {
    text: &'a str,
    shown: &'a str,
    line: usize,
    stock: bool,
    tags: Vec<&'static str>,
    now: AfterSentence<'a>,
}

#[derive(Serialize)]
struct ClaimsJson<'a> {
    counts: CountsJson,
    cut: Vec<CutJson<'a>>,
    replaced: Vec<ReplacedJson<'a>>,
    added: Vec<AfterSentence<'a>>,
}

fn claims_json(report: &SentenceReport) -> ClaimsJson<'_> {
    let cut = report
        .cut
        .iter()
        .map(|claim| {
            let sentence = &report.before[claim.index];
            CutJson {
                text: &sentence.text,
                shown: &sentence.shown,
                line: sentence.line,
                stock: sentence.stock,
                tags: claim.tags.clone(),
                nearby: claim
                    .nearby
                    .iter()
                    .map(|j| AfterSentence::from(&report.after[*j]))
                    .collect(),
            }
        })
        .collect();
    let replaced = report
        .replaced
        .iter()
        .map(|claim| {
            let sentence = &report.before[claim.index];
            ReplacedJson {
                text: &sentence.text,
                shown: &sentence.shown,
                line: sentence.line,
                stock: sentence.stock,
                tags: claim_tags(&sentence.text),
                now: AfterSentence::from(&report.after[claim.now]),
            }
        })
        .collect();
    let added = report
        .added
        .iter()
        .map(|j| AfterSentence::from(&report.after[*j]))
        .collect();
    ClaimsJson {
        counts: counts(report),
        cut,
        replaced,
        added,
    }
}

#[derive(Serialize)]
struct ChangedJson<'a> {
    kind: &'static str,
    line: usize,
    was: Option<SentenceJson<'a>>,
    tags: Vec<String>,
    now: Vec<AfterSentence<'a>>,
}

#[derive(Serialize)]
struct DiffJson<'a> {
    counts: CountsJson,
    changes: Vec<ChangedJson<'a>>,
}

fn label(status: BeforeStatus) -> &'static str {
    match status {
        BeforeStatus::Reworded => "reworded",
        BeforeStatus::Split => "split",
        BeforeStatus::Merged => "joined",
        BeforeStatus::Replaced => "replaced",
        BeforeStatus::Cut => "cut",
        BeforeStatus::Kept => "kept",
    }
}

/// The same walk as `diff_sentences`, kept here because the JSON carries the
/// whole sentence, not only its shown text.
fn changes_json(report: &SentenceReport) -> DiffJson<'_> {
    let claimed = claimed_after(&report.before, &report.after, &report.alignment);
    let mut shown: HashSet<usize> = HashSet::new();
    let mut changes = Vec::new();
    for (i, sentence) in report.before.iter().enumerate() {
        let entry = &report.alignment.before[i];
        if entry.status == BeforeStatus::Kept {
            continue;
        }
        let targets = if entry.status == BeforeStatus::Cut {
            nearby_after(&report.alignment, i, report.after.len(), &claimed)
        } else {
            entry.to.clone()
        };
        let fresh: Vec<usize> = targets.into_iter().filter(|j| !shown.contains(j)).collect();
        for j in &fresh {
            shown.insert(*j);
        }
        let kind = if entry.status == BeforeStatus::Cut && !fresh.is_empty() {
            CUT_BESIDE
        } else {
            label(entry.status)
        };
        let mut tags: Vec<String> = Vec::new();
        if entry.status == BeforeStatus::Cut {
            tags.extend(claim_tags(&sentence.text).into_iter().map(str::to_owned));
            if sentence.stock {
                tags.push("stock".to_owned());
            }
        }
        changes.push(ChangedJson {
            kind,
            line: sentence.line,
            was: Some(SentenceJson::from(sentence)),
            tags,
            now: fresh
                .iter()
                .map(|j| AfterSentence::from(&report.after[*j]))
                .collect(),
        });
    }
    for (j, sentence) in report.after.iter().enumerate() {
        if claimed.contains(&j) || shown.contains(&j) {
            continue;
        }
        changes.push(ChangedJson {
            kind: if report.alignment.after[j].status == super::align::AfterStatus::Added {
                "added"
            } else {
                "short or split-off"
            },
            line: sentence.line,
            was: None,
            tags: Vec::new(),
            now: vec![AfterSentence::from(sentence)],
        });
    }
    DiffJson {
        counts: counts(report),
        changes,
    }
}

fn quote(text: &str) -> String {
    if text.encode_utf16().count() > 120 {
        let mut units = 0usize;
        let mut end = text.len();
        for (index, c) in text.char_indices() {
            if units + c.len_utf16() > 117 {
                end = index;
                break;
            }
            units += c.len_utf16();
        }
        format!("\"{}…\"", &text[..end])
    } else {
        format!("\"{text}\"")
    }
}

fn mark_text(sentence: &Sentence, tags: &[&'static str]) -> String {
    let mut marks: Vec<&str> = tags.to_vec();
    if sentence.stock {
        marks.push("stock");
    }
    if marks.is_empty() {
        String::new()
    } else {
        format!(" [{}]", marks.join(", "))
    }
}

fn format_ledger(entries: &[LedgerEntry<'_>], file: Option<&str>) -> String {
    let tagged = entries
        .iter()
        .filter(|entry| !entry.tags.is_empty())
        .count();
    let mut lines = vec![
        match file {
            Some(file) => format!("# Claim ledger: {file}"),
            None => "# Claim ledger".to_owned(),
        },
        String::new(),
        format!(
            "{}, {} with a tag. Tick a line when the rewrite still says it. For a line you cut, write why.",
            counted(entries.len(), "sentence"),
            tagged
        ),
        "Tags are hints: number, cause, condition, obligation, comparison, name.".to_owned(),
        String::new(),
    ];
    for entry in entries {
        let tags = if entry.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", entry.tags.join(", "))
        };
        lines.push(format!("- [ ] L{}{tags} {}", entry.line, entry.shown));
    }
    lines.join("\n")
}

fn format_coverage(report: &SentenceReport, before: &str, after: &str) -> String {
    let counts = &report.alignment.counts;
    let mut lines = vec![
        format!(
            "{before} → {after}  {} → {}",
            counted(report.before.len(), "prose sentence"),
            report.after.len()
        ),
        format!(
            "  kept {} · reworded {} · split {} · joined {} · replaced {} · cut {} · added {} · short or split-off {}",
            counts.kept,
            counts.reworded,
            counts.split,
            counts.merged,
            counts.replaced,
            counts.cut,
            report.added.len(),
            report.extra.len()
        ),
    ];
    let mut section = |label: &str, items: Vec<String>| {
        if items.is_empty() {
            return;
        }
        lines.push(String::new());
        lines.push(format!("{label} ({})", items.len()));
        lines.extend(items);
    };
    section(
        "Cut: no sentence in the rewrite says this",
        report
            .cut
            .iter()
            .map(|claim| {
                let sentence = &report.before[claim.index];
                let mut text = format!(
                    "  L{}{} {}",
                    sentence.line,
                    mark_text(sentence, &claim.tags),
                    quote(&sentence.shown)
                );
                if !claim.nearby.is_empty() {
                    let nearby: Vec<String> = claim
                        .nearby
                        .iter()
                        .map(|j| {
                            let near = &report.after[*j];
                            format!("L{} {}", near.line, quote(&near.shown))
                        })
                        .collect();
                    text.push_str(&format!(
                        "\n      nearby in the rewrite: {}",
                        nearby.join(" ")
                    ));
                }
                text
            })
            .collect(),
    );
    section(
        "Replaced: a sentence that shares few words with its replacement",
        report
            .replaced
            .iter()
            .map(|claim| {
                let sentence = &report.before[claim.index];
                let now = &report.after[claim.now];
                format!(
                    "  L{} {}\n      became L{} {}",
                    sentence.line,
                    quote(&sentence.shown),
                    now.line,
                    quote(&now.shown)
                )
            })
            .collect(),
    );
    section(
        "Added: no sentence in the original says this",
        report
            .added
            .iter()
            .map(|j| {
                let sentence = &report.after[*j];
                format!("  L{} {}", sentence.line, quote(&sentence.shown))
            })
            .collect(),
    );
    section(
        "Short or split-off: no single sentence in the original accounts for these. Check each against the sentence it came from",
        report
            .extra
            .iter()
            .map(|j| {
                let sentence = &report.after[*j];
                format!("  L{} {}", sentence.line, quote(&sentence.shown))
            })
            .collect(),
    );
    if report.before.is_empty() {
        lines.push(String::new());
        lines.push(
            "The original has no prose sentences, so there is nothing to compare the rewrite with."
                .to_owned(),
        );
    }
    lines.push(String::new());
    lines.push(
        "The match is by shared words. A sentence reworded beyond recognition shows as a cut plus an addition. Read each one against the original."
            .to_owned(),
    );
    if report
        .cut
        .iter()
        .any(|claim| report.before[claim.index].stock)
    {
        lines.push("[stock] marks a sentence that lint flags as a stock phrase. Cutting it is usually on purpose.".to_owned());
    }
    lines.push(
        "This list holds only what was cut, replaced, added or left without a single source. \"100x text diff\" also shows the reworded sentences."
            .to_owned(),
    );
    lines.join("\n")
}

fn findings(source: &str, file: &str, profile: &str) -> Result<Vec<super::model::Finding>, Fail> {
    lint_source(
        source,
        &LintOptions {
            profile: (profile != "auto").then(|| profile.to_owned()),
            file: (file != "-").then(|| file.to_owned()),
            ..Default::default()
        },
    )
    .map(|report| report.findings)
    .map_err(Fail::new)
}

fn profile_option(parsed: &super::ParsedArgs) -> Result<String, Fail> {
    pick(
        parsed.value("profile"),
        &[
            "auto",
            "ui",
            "docs",
            "article",
            "message",
            "marketing",
            "narrative",
        ],
        "auto",
        "profile",
    )
}

pub(crate) fn run_claims(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(CLAIMS_HELP);
        return Ok(0);
    }
    let parsed = parse_command("claims", argv, &[("profile", true), ("json", false)])?;
    if parsed.positionals.is_empty() || parsed.positionals.len() > 2 {
        return Err(Fail::code(
            2,
            "claims needs one file for a checklist, or two files (<before> <after>) for what was cut or added",
        ));
    }
    check_stdin_twice("claims", &parsed.positionals)?;
    let before_path = &parsed.positionals[0];
    let after_path = parsed.positionals.get(1);
    let file = if before_path == "-" {
        after_path.map_or(before_path.as_str(), String::as_str)
    } else {
        before_path.as_str()
    };
    let before = read_source_in(&ctx.cwd, before_path)?;
    if after_path.is_none() {
        if parsed.flag("profile") {
            return Err(Fail::code(
                2,
                "claims takes --profile only with two files, where it marks the stock phrases that were cut",
            ));
        }
        let sentences = prose_sentences(&before, Some(file));
        let entries: Vec<LedgerEntry<'_>> = sentences
            .iter()
            .map(|sentence| LedgerEntry {
                text: &sentence.text,
                shown: &sentence.shown,
                line: sentence.line,
                tags: claim_tags(&sentence.text),
            })
            .collect();
        if parsed.flag("json") {
            let value = serde_json::to_string_pretty(&entries)
                .map_err(|error| Fail::new(error.to_string()))?;
            ctx.say(super::in_our_words(&value));
        } else {
            ctx.say(super::in_our_words(&format_ledger(
                &entries,
                Some(before_path),
            )));
        }
        return Ok(0);
    }
    let after_text = read_source_in(&ctx.cwd, after_path.unwrap())?;
    let profile = profile_option(&parsed)?;
    let findings = findings(&before, file, &profile)?;
    let report = compare_sentences(&before, &after_text, Some(file), Some(&findings));
    if parsed.flag("json") {
        let value = serde_json::to_string_pretty(&claims_json(&report))
            .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(super::in_our_words(&value));
    } else {
        ctx.say(super::in_our_words(&format_coverage(
            &report,
            before_path,
            after_path.unwrap(),
        )));
    }
    Ok(0)
}

pub(crate) fn run_diff(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(DIFF_HELP);
        return Ok(0);
    }
    let parsed = parse_command("diff", argv, &[("profile", true), ("json", false)])?;
    if parsed.positionals.len() != 2 {
        return Err(Fail::code(2, "diff needs two files: <before> <after>"));
    }
    check_stdin_twice("diff", &parsed.positionals)?;
    let before_path = &parsed.positionals[0];
    let after_path = &parsed.positionals[1];
    let file = if before_path == "-" {
        after_path.as_str()
    } else {
        before_path.as_str()
    };
    let before = read_source_in(&ctx.cwd, before_path)?;
    let after = read_source_in(&ctx.cwd, after_path)?;
    let profile = profile_option(&parsed)?;
    let findings = findings(&before, file, &profile)?;
    let report = compare_sentences(&before, &after, Some(file), Some(&findings));
    if parsed.flag("json") {
        let value = serde_json::to_string_pretty(&changes_json(&report))
            .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(super::in_our_words(&value));
    } else {
        ctx.say(super::in_our_words(&super::diff::format_diff(
            &report,
            Some(before_path),
            Some(after_path),
        )));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_json_matches_the_upstream_report() {
        let before = include_str!("fixtures/padded.demo");
        let after = include_str!("fixtures/check_plain.md");
        let findings = findings(before, "padded.demo", "auto").expect("lint");
        let report = compare_sentences(before, after, Some("padded.demo"), Some(&findings));
        let json = serde_json::to_string_pretty(&claims_json(&report)).expect("json");
        assert_eq!(json, include_str!("fixtures/claims_plain.json").trim_end());
    }

    #[test]
    fn quote_counts_utf16_units() {
        let text = "😀".repeat(61);
        assert_eq!(quote(&text), format!("\"{}…\"", "😀".repeat(58)));
    }

    #[test]
    fn ledger_lists_every_sentence_with_its_tags() {
        let sentences = prose_sentences(include_str!("fixtures/padded.demo"), Some("padded.demo"));
        let entries: Vec<LedgerEntry<'_>> = sentences
            .iter()
            .map(|sentence| LedgerEntry {
                text: &sentence.text,
                shown: &sentence.shown,
                line: sentence.line,
                tags: claim_tags(&sentence.text),
            })
            .collect();
        let text = format_ledger(&entries, Some("padded.demo"));
        assert!(text.starts_with("# Claim ledger: padded.demo\n\n6 sentences, 3 with a tag."));
        assert!(text.contains("- [ ] L3 [number, obligation, name] In the event that"));
    }
}
