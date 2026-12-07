// Modified for Distill by Samuel Fajreldines, 2026.
//! What a rewrite did, in numbers a reader can check (upstream `lib/changes.mjs`).

use std::collections::HashSet;

use serde::Serialize;

use super::align::{BeforeStatus, content_stems};
use super::claims::{SentenceReport, commits_to, stock_sentences};
use super::model::{Finding, Report};
use super::voice::{Collector, CutVoice, Voice, add_voice, compare_cut_voice, compare_voice};

const REBUILT_SHARE: f64 = 0.3;
const REBUILT_MIN: usize = 4;
const CLAIM_MIN_STEMS: usize = 5;
const RULE_MIN_STEMS: usize = 3;

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shorten(text: &str) -> String {
    if text.encode_utf16().count() > 80 {
        let mut units = 0usize;
        let mut end = text.len();
        let mut split = false;
        for (index, c) in text.char_indices() {
            if units + c.len_utf16() > 77 {
                end = index;
                // Upstream cuts at a UTF-16 index, which can land inside a
                // surrogate pair; the lone half it keeps is U+FFFD when written.
                split = units < 77;
                break;
            }
            units += c.len_utf16();
        }
        format!("{}{}…", &text[..end], if split { "\u{FFFD}" } else { "" })
    } else {
        text.to_owned()
    }
}

fn noun(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn listed(report: &SentenceReport, items: &[usize], limit: usize) -> String {
    let shown: Vec<String> = items
        .iter()
        .take(limit)
        .map(|index| {
            let sentence = &report.after[*index];
            format!("\"{}\" (line {})", shorten(&sentence.shown), sentence.line)
        })
        .collect();
    if items.len() > limit {
        format!("{}; +{} more", shown.join("; "), items.len() - limit)
    } else {
        shown.join("; ")
    }
}

fn is_lost_claim(report: &SentenceReport, claim: &super::claims::CutClaim) -> bool {
    let sentence = &report.before[claim.index];
    if !commits_to(&claim.tags) {
        return false;
    }
    let rule = claim.tags.contains(&"obligation") || claim.tags.contains(&"condition");
    content_stems(&sentence.text).len()
        >= if rule {
            RULE_MIN_STEMS
        } else {
            CLAIM_MIN_STEMS
        }
}

#[derive(Serialize, Clone)]
pub(crate) struct VoicePair {
    pub before: VoiceJson,
    pub after: VoiceJson,
}

#[derive(Serialize, Clone)]
pub(crate) struct VoiceJson {
    pub contractions: usize,
    #[serde(rename = "firstPerson")]
    pub first_person: usize,
    pub questions: usize,
}

impl From<Voice> for VoiceJson {
    fn from(voice: Voice) -> Self {
        VoiceJson {
            contractions: voice.contractions,
            first_person: voice.first_person,
            questions: voice.questions,
        }
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct Sentences {
    pub before: usize,
    pub after: usize,
    pub kept: usize,
    pub reworded: usize,
    pub split: usize,
    pub merged: usize,
    pub replaced: usize,
    pub cut: usize,
    pub added: usize,
    pub extra: usize,
    pub voice: VoicePair,
}

fn voice_of_kept(report: &SentenceReport, stock: &HashSet<String>) -> (Voice, Voice) {
    let mut before = Voice::default();
    let mut after = Voice::default();
    let mut seen: HashSet<usize> = HashSet::new();
    for (i, entry) in report.alignment.before.iter().enumerate() {
        if entry.to.is_empty()
            || !matches!(
                entry.status,
                BeforeStatus::Kept
                    | BeforeStatus::Reworded
                    | BeforeStatus::Split
                    | BeforeStatus::Merged
            )
        {
            continue;
        }
        let sentence = &report.before[i];
        if stock.contains(&normalize(&sentence.text)) {
            continue;
        }
        let now: Vec<usize> = entry
            .to
            .iter()
            .copied()
            .filter(|j| !seen.contains(j))
            .collect();
        for j in &entry.to {
            seen.insert(*j);
        }
        let was = sentence.text.clone();
        let text = now
            .iter()
            .map(|j| report.after[*j].text.clone())
            .collect::<Vec<_>>()
            .join(" ");
        if now.len() == 1 && text == was {
            continue;
        }
        add_voice(&mut before, &was);
        add_voice(&mut after, &text);
    }
    (before, after)
}

fn voice_of_cut(report: &SentenceReport, stock: &HashSet<String>) -> CutVoice {
    let mut whole = Voice::default();
    let mut left = Voice::default();
    let mut cut = Voice::default();
    for sentence in &report.before {
        add_voice(&mut whole, &sentence.text);
    }
    for sentence in &report.after {
        add_voice(&mut left, &sentence.text);
    }
    for (i, entry) in report.alignment.before.iter().enumerate() {
        if entry.status == BeforeStatus::Cut && !stock.contains(&normalize(&report.before[i].text))
        {
            add_voice(&mut cut, &report.before[i].text);
        }
    }
    CutVoice { whole, left, cut }
}

pub(crate) fn sentence_changes(
    report: &SentenceReport,
    findings: &[Finding],
    profile: &str,
    level: &str,
    collector: &mut dyn Collector,
) -> Sentences {
    let total = report.before.len();
    let stock = stock_sentences(&report.before, findings);
    let mut lost_claims: Vec<&super::claims::CutClaim> = report
        .cut
        .iter()
        .filter(|claim| {
            is_lost_claim(report, claim)
                && !stock.contains(&normalize(&report.before[claim.index].text))
        })
        .collect();
    let mut added: Vec<usize> = report.added.clone();

    let mut replaced: Vec<(&super::claims::CutClaim, usize)> = Vec::new();
    for claim in &lost_claims {
        let Some(fresh) = claim.nearby.iter().find(|j| added.contains(j)).copied() else {
            continue;
        };
        replaced.push((claim, fresh));
        added.retain(|j| *j != fresh);
    }
    lost_claims.retain(|claim| !replaced.iter().any(|(cut, _)| std::ptr::eq(*cut, *claim)));
    if !replaced.is_empty() {
        let pairs: Vec<String> = replaced
            .iter()
            .take(3)
            .map(|(claim, fresh)| {
                let cut = &report.before[claim.index];
                let now = &report.after[*fresh];
                format!(
                    "\"{}\" (line {}) became \"{}\" (line {})",
                    shorten(&cut.shown),
                    cut.line,
                    shorten(&now.shown),
                    now.line
                )
            })
            .collect();
        let plural = replaced.len() == 1;
        let more = if replaced.len() > 3 {
            format!("; +{} more", replaced.len() - 3)
        } else {
            String::new()
        };
        collector.warn(
            "sentence-replaced",
            format!(
                "{} that state{} a claim {} replaced by {} that share{} almost no words: {}{}. Check that the new sentence says the same thing",
                noun(replaced.len(), "sentence"),
                if plural { "s" } else { "" },
                if plural { "was" } else { "were" },
                if plural { "one" } else { "ones" },
                if plural { "s" } else { "" },
                pairs.join("; "),
                more
            ),
        );
    }

    if !added.is_empty() {
        collector.warn(
            "sentence-added",
            format!(
                "{} in the rewrite say{} something no sentence of the original says: {}. Remove {}, or check that the original says the same",
                noun(added.len(), "sentence"),
                if added.len() == 1 { "s" } else { "" },
                listed(report, &added, 3),
                if added.len() == 1 { "it" } else { "them" }
            ),
        );
    }

    if !lost_claims.is_empty() {
        let items: Vec<usize> = lost_claims.iter().map(|claim| claim.index).collect();
        // `listed` reads the rewrite; cut claims are sentences of the original.
        let shown: Vec<String> = items
            .iter()
            .take(3)
            .map(|index| {
                let sentence = &report.before[*index];
                format!("\"{}\" (line {})", shorten(&sentence.shown), sentence.line)
            })
            .collect();
        let tail = if items.len() > 3 {
            format!("; +{} more", items.len() - 3)
        } else {
            String::new()
        };
        collector.warn(
            "claim-cut",
            format!(
                "{} that state{} a cause, condition, rule or comparison {} no counterpart in the rewrite: {}{}. Check that cutting {} was on purpose",
                noun(lost_claims.len(), "sentence"),
                if lost_claims.len() == 1 { "s" } else { "" },
                if lost_claims.len() == 1 { "has" } else { "have" },
                shown.join("; "),
                tail,
                if lost_claims.len() == 1 { "it" } else { "them" }
            ),
        );
    }

    let rebuilt = REBUILT_MIN.max((total as f64 * REBUILT_SHARE).ceil() as usize);
    if report.alignment.counts.merged >= rebuilt {
        collector.warn(
            "sentences-joined",
            format!(
                "{} of {total} sentences were joined into longer ones. Check that the rhythm and the author's phrasing survive",
                report.alignment.counts.merged
            ),
        );
    }
    if report.alignment.counts.split >= rebuilt {
        collector.warn(
            "sentences-split",
            format!(
                "{} of {total} sentences were split into shorter ones. Check that the rhythm and the author's phrasing survive",
                report.alignment.counts.split
            ),
        );
    }

    let (voice_before, voice_after) = voice_of_kept(report, &stock);
    let warned = compare_voice(&voice_before, &voice_after, profile, level, collector);
    compare_cut_voice(
        &voice_of_cut(report, &stock),
        profile,
        level,
        collector,
        &warned,
    );
    Sentences {
        before: total,
        after: report.after.len(),
        kept: report.alignment.counts.kept,
        reworded: report.alignment.counts.reworded,
        split: report.alignment.counts.split,
        merged: report.alignment.counts.merged,
        replaced: report.alignment.counts.replaced,
        cut: report.alignment.counts.cut,
        added: report.alignment.counts.added,
        extra: report.extra.len(),
        voice: VoicePair {
            before: voice_before.into(),
            after: voice_after.into(),
        },
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct RuleDelta {
    pub rule: String,
    pub before: usize,
    pub after: usize,
}

#[derive(Serialize, Clone)]
pub(crate) struct Tells {
    pub removed: Vec<RuleDelta>,
    pub added: Vec<RuleDelta>,
}

fn counts(report: &Report) -> Vec<(&str, usize)> {
    report
        .by_rule
        .iter()
        .filter(|entry| entry.kind == "slop")
        .map(|entry| (entry.rule.as_str(), entry.count.0 as usize))
        .collect()
}

pub(crate) fn tell_changes(was: &Report, now: &Report) -> Tells {
    let before = counts(was);
    let after = counts(now);
    let mut removed: Vec<RuleDelta> = Vec::new();
    for (rule, count) in &before {
        let after_count = after
            .iter()
            .find(|(name, _)| name == rule)
            .map_or(0, |(_, count)| *count);
        if after_count < *count {
            removed.push(RuleDelta {
                rule: (*rule).to_owned(),
                before: *count,
                after: after_count,
            });
        }
    }
    let mut added: Vec<RuleDelta> = Vec::new();
    for (rule, count) in &after {
        let before_count = before
            .iter()
            .find(|(name, _)| name == rule)
            .map_or(0, |(_, count)| *count);
        if *count > before_count {
            added.push(RuleDelta {
                rule: (*rule).to_owned(),
                before: before_count,
                after: *count,
            });
        }
    }
    removed.sort_by(|a, b| (b.before - b.after).cmp(&(a.before - a.after)));
    Tells { removed, added }
}

#[cfg(test)]
mod tests {
    use super::shorten;

    #[test]
    fn shorten_marks_a_cut_surrogate_pair() {
        let long = "😀".repeat(41);
        assert_eq!(shorten(&long), format!("{}\u{FFFD}…", "😀".repeat(38)));
    }

    #[test]
    fn shorten_counts_utf16_units_like_javascript() {
        let long = "😀".repeat(41);
        let short = shorten(&long);
        assert!(short.ends_with('…'));
        assert!(short.encode_utf16().count() <= 78);

        let fits = "😀".repeat(40);
        assert_eq!(shorten(&fits), fits);
    }
}
