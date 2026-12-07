// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text diff`: the sentences a rewrite changed, side by side
//! (upstream `lib/diff.mjs`).
#![allow(dead_code)]

use std::collections::HashSet;

use super::align::BeforeStatus;
use super::claims::{SentenceReport, claim_tags, claimed_after, nearby_after};

const CUT_BESIDE: &str = "cut, the rewrite has a sentence in its place";

pub(crate) struct DiffChange {
    pub kind: &'static str,
    pub line: usize,
    pub was: Option<String>,
    pub tags: Vec<String>,
    pub now: Vec<String>,
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    } else {
        text.to_owned()
    }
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

pub(crate) fn diff_sentences(report: &SentenceReport) -> Vec<DiffChange> {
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
        changes.push(DiffChange {
            kind,
            line: sentence.line,
            was: Some(sentence.shown.clone()),
            tags,
            now: fresh
                .iter()
                .map(|j| report.after[*j].shown.clone())
                .collect(),
        });
    }
    for (j, sentence) in report.after.iter().enumerate() {
        if claimed.contains(&j) || shown.contains(&j) {
            continue;
        }
        changes.push(DiffChange {
            kind: if report.alignment.after[j].status == super::align::AfterStatus::Added {
                "added"
            } else {
                "short or split-off"
            },
            line: sentence.line,
            was: None,
            tags: Vec::new(),
            now: vec![sentence.shown.clone()],
        });
    }
    changes
}

pub(crate) fn format_diff(
    report: &SentenceReport,
    before: Option<&str>,
    after: Option<&str>,
) -> String {
    let changes = diff_sentences(report);
    let counts = &report.alignment.counts;
    let head = match (before, after) {
        (Some(before), Some(after)) => format!("{before} → {after}  "),
        _ => String::new(),
    };
    let mut lines = vec![
        format!(
            "{head}{} → {}",
            super::report::counted(report.before.len(), "prose sentence"),
            report.after.len()
        ),
        format!(
            "  {} kept word for word or nearly, {} shown below",
            counts.kept,
            changes.len()
        ),
    ];
    for change in &changes {
        let where_text = if change.was.is_some() {
            format!(" · L{}", change.line)
        } else {
            format!(" · L{} of the rewrite", change.line)
        };
        let tags = if change.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", change.tags.join(", "))
        };
        lines.push(String::new());
        lines.push(format!("{}{}{}", change.kind, where_text, tags));
        if let Some(was) = &change.was {
            lines.push(format!("  - {}", clip(was, 300)));
        }
        for piece in &change.now {
            lines.push(format!("  + {}", clip(piece, 300)));
        }
    }
    if report.before.is_empty() {
        lines.push(String::new());
        lines.push(
            "The original has no prose sentences, so there is nothing to compare the rewrite with."
                .to_owned(),
        );
    } else if changes.is_empty() {
        lines.push(String::new());
        lines.push("No sentence changed.".to_owned());
    }
    if changes
        .iter()
        .any(|change| change.tags.iter().any(|tag| tag == "stock"))
    {
        lines.push(String::new());
        lines.push("[stock] marks a sentence that lint flags as a stock phrase. Cutting it is usually on purpose.".to_owned());
    }
    lines.join("\n")
}
