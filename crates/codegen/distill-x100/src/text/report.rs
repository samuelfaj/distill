// Modified for Distill by Samuel Fajreldines, 2026.
//! What the lint report says to a person (upstream `lib/report.mjs`).

use super::lint::{BURSTINESS_MIN_SENTENCES, CLARITY_BANDS, EVEN_BELOW, SLOP_BANDS};
use super::model::{Finding, Report};
use super::text::js_number;

pub fn counted(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn limits(bands: &[(f64, &'static str)]) -> String {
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
}

fn gloss() -> String {
    [
        format!(
            "  slop: stock phrases and padding per 1,000 words ({})",
            limits(SLOP_BANDS)
        ),
        format!(
            "  clarity: hard-to-read patterns per 1,000 words ({})",
            limits(CLARITY_BANDS)
        ),
        format!(
            "  burstiness: how much sentence length varies. Under {} is even, and it is judged from {} sentences",
            js_number(EVEN_BELOW),
            BURSTINESS_MIN_SENTENCES
        ),
        "  grade: the US school grade it takes to read this. ease: 0 to 100, higher is easier"
            .to_owned(),
    ]
    .join("\n")
}

struct Part {
    rule: String,
    matches: Vec<String>,
    notes: Vec<String>,
}

struct Group {
    location: String,
    quote: String,
    parts: Vec<Part>,
}

fn group_findings(findings: &[&Finding]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for finding in findings {
        let quote = finding
            .shown
            .clone()
            .unwrap_or_else(|| finding.quote.clone());
        let line = js_number(finding.line.0);
        let location = match &finding.key {
            Some(key) => format!("{key} (line {line})"),
            None => format!("line {line}"),
        };
        let index = match groups
            .iter()
            .position(|group| group.location == location && group.quote == quote)
        {
            Some(index) => index,
            None => {
                groups.push(Group {
                    location: location.clone(),
                    quote: quote.clone(),
                    parts: Vec::new(),
                });
                groups.len() - 1
            }
        };
        let group = &mut groups[index];
        let part = match group
            .parts
            .iter()
            .position(|part| part.rule == finding.rule)
        {
            Some(index) => &mut group.parts[index],
            None => {
                group.parts.push(Part {
                    rule: finding.rule.clone(),
                    matches: Vec::new(),
                    notes: Vec::new(),
                });
                group.parts.last_mut().unwrap()
            }
        };
        if let Some(matched) = &finding.matched
            && matched.chars().count() < 60
            && !part.matches.contains(matched)
        {
            part.matches.push(matched.clone());
        }
        if let Some(note) = &finding.note
            && !part.notes.contains(note)
        {
            part.notes.push(note.clone());
        }
    }
    groups
}

fn hint_for(id: &str) -> String {
    match super::rules::rule_by_id(id) {
        Some(rule) => format!("    {id}: {}", rule.fix),
        None => format!("    {id}:"),
    }
}

pub fn format_lint(report: &Report, max: usize, gloss_wanted: bool) -> String {
    let label = report.file.as_deref().unwrap_or("(stdin)");
    let inferred = if report.profile_inferred {
        " (inferred)"
    } else {
        ""
    };
    let mut lines = vec![format!(
        "{label}  [{}{} · {} · {}]",
        report.profile, inferred, report.level, report.format
    )];
    if report.left_out.0 > 0.0 {
        let unit = if report.format == "prose" {
            "block"
        } else {
            "string"
        };
        let mut note = format!(
            "  NOTE  {} in another script (Chinese, Russian, Arabic and so on) {} not scored, because the rules are patterns for English.",
            counted(report.left_out.0 as usize, unit),
            if report.left_out.0 == 1.0 {
                "is"
            } else {
                "are"
            }
        );
        if !report.english {
            note.push_str(" Most of this text is in that script, so the scores say little.");
        }
        lines.push(note);
    } else if let Some(kind) = &report.source_kind {
        let what = if kind == "markup" {
            "HTML or other markup"
        } else {
            "source code"
        };
        let words = if kind == "markup" {
            "the words the page shows"
        } else {
            "the strings a person reads"
        };
        lines.push(format!(
            "  NOTE  this is {what}, not text a person reads, and its tags and names count as words, so the scores say little. Lint {words} instead: put them in a text file, one per line."
        ));
    } else if !report.english {
        lines.push(
            "  NOTE  the text does not look English (Spanish, German and so on), and the rules are patterns for English, so the scores say little. Grade and ease are not shown."
                .to_owned(),
        );
    }
    if let Some(guessed) = &report.guessed_ui {
        lines.push(format!(
            "  NOTE  profile guessed: ui, because no line has more than {}. If this is prose, run the same command with --profile docs.",
            counted(guessed.longest.0 as usize, "word")
        ));
    }
    if report.metrics.words.0 == 0.0 {
        lines.push("  No text to score: the input has no words.".to_owned());
        return lines.join("\n");
    }
    lines.push(format!(
        "  slop {}/1k words {}   clarity {}/1k {}   {}, {}",
        js_number(report.scores.slop.0),
        report.scores.slop_band,
        js_number(report.scores.clarity.0),
        report.scores.clarity_band,
        counted(report.metrics.words.0 as usize, "word"),
        counted(report.metrics.sentences.0 as usize, "sentence")
    ));
    if gloss_wanted {
        lines.push(gloss());
    }
    lines.push(format!(
        "  sentence length mean {}, spread {}, burstiness {}   grade {}, ease {}",
        js_number(report.metrics.mean_sentence.0),
        js_number(report.metrics.stdev_sentence.0),
        js_number(report.metrics.burstiness.0),
        report
            .metrics
            .grade
            .map(|value| js_number(value.0))
            .unwrap_or_else(|| "–".to_owned()),
        report
            .metrics
            .ease
            .map(|value| js_number(value.0))
            .unwrap_or_else(|| "–".to_owned())
    ));
    if !report.english {
        if !report.findings.is_empty() {
            lines.push(format!(
                "  {} not listed: the rules are patterns for English. \"--json\" still has them.",
                counted(report.findings.len(), "possible finding")
            ));
        }
        return lines.join("\n");
    }
    if !report.by_rule.is_empty() {
        let top: Vec<String> = report
            .by_rule
            .iter()
            .take(8)
            .map(|entry| format!("{} ×{}", entry.rule, js_number(entry.count.0)))
            .collect();
        lines.push(format!("  top rules: {}", top.join(", ")));
    }
    let mut ranked: Vec<&Finding> = report.findings.iter().collect();
    ranked.sort_by(|a, b| {
        b.weight
            .0
            .partial_cmp(&a.weight.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                a.line
                    .0
                    .partial_cmp(&b.line.0)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    if max > 0 && ranked.len() > max {
        ranked.truncate(max);
    }
    ranked.sort_by(|a, b| {
        a.line
            .0
            .partial_cmp(&b.line.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for group in group_findings(&ranked) {
        let parts: Vec<String> = group
            .parts
            .iter()
            .map(|part| {
                let mut said = part.rule.clone();
                if !part.notes.is_empty() {
                    said.push_str(&format!(" [{}]", part.notes.join("; ")));
                }
                if !part.matches.is_empty() {
                    said.push_str(&format!(" ({})", part.matches.join(", ")));
                }
                said
            })
            .collect();
        lines.push(format!("  {}  {}", group.location, parts.join("; ")));
        lines.push(format!("      \"{}\"", group.quote));
    }
    if report.findings.len() > ranked.len() {
        lines.push(format!(
            "  … {} (use --max 0 to list all)",
            counted(report.findings.len() - ranked.len(), "more finding")
        ));
    }
    let mut hints: Vec<&str> = Vec::new();
    for finding in &ranked {
        if !hints.contains(&finding.rule.as_str()) {
            hints.push(finding.rule.as_str());
        }
    }
    if !hints.is_empty() {
        lines.push("  fixes:".to_owned());
        for hint in hints {
            lines.push(hint_for(hint));
        }
    }
    lines.join("\n")
}

fn pad_end(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - length))
}

pub fn format_summary_table(reports: &[Report]) -> String {
    let mut rows: Vec<Vec<String>> = vec![vec![
        "file".to_owned(),
        "profile".to_owned(),
        "words".to_owned(),
        "slop".to_owned(),
        "band".to_owned(),
        "clarity".to_owned(),
        "band".to_owned(),
    ]];
    for report in reports {
        rows.push(vec![
            report.file.clone().unwrap_or_else(|| "(stdin)".to_owned()),
            report.profile.clone(),
            js_number(report.metrics.words.0),
            js_number(report.scores.slop.0),
            report.scores.slop_band.clone(),
            js_number(report.scores.clarity.0),
            report.scores.clarity_band.clone(),
        ]);
    }
    let mut widths = vec![0usize; rows[0].len()];
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(index, cell)| {
                    if index == row.len() - 1 {
                        cell.clone()
                    } else {
                        pad_end(cell, widths[index])
                    }
                })
                .collect();
            cells.join("  ").trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
