// Modified for Distill by Samuel Fajreldines, 2026.
//! Pairs the sentences of a text with the sentences of its rewrite
//! (upstream `lib/align.mjs`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

const STOPWORDS: &[&str] = &[
    "a", "about", "above", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as",
    "at", "be", "because", "been", "before", "being", "below", "between", "both", "but", "by",
    "can", "could", "did", "do", "does", "doing", "down", "during", "each", "few", "for", "from",
    "further", "had", "has", "have", "having", "he", "her", "here", "hers", "him", "his", "how",
    "i", "if", "in", "into", "is", "it", "its", "itself", "just", "let", "me", "more", "most",
    "my", "no", "nor", "not", "of", "off", "on", "once", "only", "or", "other", "our", "out",
    "over", "own", "same", "she", "should", "so", "some", "such", "than", "that", "the", "their",
    "theirs", "them", "then", "there", "these", "they", "this", "those", "through", "to", "too",
    "under", "until", "up", "cannot", "very", "was", "we", "were", "what", "when", "where",
    "which", "while", "who", "whom", "why", "will", "with", "would", "you", "your", "yours",
    "yourself",
];

const STEM_LENGTH: usize = 5;
const KEPT_SHARE: f64 = 0.8;
const KEPT_DICE: f64 = 0.7;
const REWORDED_SHARE: f64 = 0.4;
const SPLIT_COVERAGE: f64 = 0.6;
const PIECE_SHARE: f64 = 0.5;
const SAME_TOPIC_STEMS: usize = 4;
const SAME_TOPIC_SUPPORT: f64 = 0.4;
const NEW_SUPPORT: f64 = 0.5;
const NEW_MIN_STEMS: usize = 6;
const SLACK: i64 = 6;
const OWNER_DICE: f64 = 0.85;
const MAX_JOIN: usize = 2;
const JOIN_SUPPORT: f64 = 0.8;
const PIECE_OWN_STEMS: usize = 2;
const REPLACED_SHARED_STEMS: usize = 2;

/// An ordered set of stems: insertion order is what the JS `Set` gives.
#[derive(Clone, Default)]
pub(crate) struct Stems {
    order: Vec<String>,
    set: HashSet<String>,
}

impl Stems {
    fn insert(&mut self, stem: String) {
        if self.set.insert(stem.clone()) {
            self.order.push(stem);
        }
    }

    pub(crate) fn contains(&self, stem: &str) -> bool {
        self.set.contains(stem)
    }

    pub(crate) fn len(&self) -> usize {
        self.order.len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &String> {
        self.order.iter()
    }
}

fn word_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?-u:\d)+(?:[.,](?-u:\d)+)+|[\p{L}\p{N}]+(?:['’][\p{L}]+)?").unwrap()
    })
}

fn code_mark() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?-u:\b)CODE(?-u:\b)").unwrap())
}

/// The words that carry a sentence, cut to five letters and stripped of function words.
pub(crate) fn content_stems(sentence: &str) -> Stems {
    let mut stems = Stems::default();
    let text = code_mark().replace_all(sentence, " ");
    for raw in word_regex().find_iter(&text) {
        let raw = raw.as_str().to_lowercase();
        let word = strip_ending(&raw);
        if STOPWORDS.contains(&word.as_str()) {
            continue;
        }
        if word.chars().count() < 3 && !word.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        stems.insert(word.chars().take(STEM_LENGTH).collect());
    }
    stems
}

fn strip_ending(word: &str) -> String {
    if let Some(base) = word
        .strip_suffix("n't")
        .or_else(|| word.strip_suffix("n’t"))
    {
        return base.to_owned();
    }
    for ending in [
        "'s", "’s", "'re", "’re", "'ve", "’ve", "'ll", "’ll", "'d", "’d", "'m", "’m",
    ] {
        if let Some(base) = word.strip_suffix(ending) {
            return base.to_owned();
        }
    }
    word.to_owned()
}

fn inverted(sets: &[Stems]) -> HashMap<String, Vec<usize>> {
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, set) in sets.iter().enumerate() {
        for stem in set.iter() {
            index.entry(stem.clone()).or_default().push(i);
        }
    }
    index
}

fn shared_counts(set: &Stems, index: &HashMap<String, Vec<usize>>) -> Vec<(usize, usize)> {
    let mut counts: Vec<(usize, usize)> = Vec::new();
    for stem in set.iter() {
        if let Some(list) = index.get(stem) {
            for j in list {
                match counts.iter_mut().find(|(at, _)| at == j) {
                    Some(entry) => entry.1 += 1,
                    None => counts.push((*j, 1)),
                }
            }
        }
    }
    counts
}

fn split_pieces(counts: &[(usize, usize)], after: &[Stems]) -> Vec<usize> {
    let mut ids: Vec<usize> = counts
        .iter()
        .filter(|(j, shared)| {
            *shared >= 2 && *shared as f64 / after[*j].len().max(1) as f64 >= PIECE_SHARE
        })
        .map(|(j, _)| *j)
        .collect();
    ids.sort_unstable();
    let mut best: Vec<usize> = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    for j in ids {
        if !run.is_empty() && *run.last().unwrap() + 1 == j {
            run.push(j);
        } else {
            run = vec![j];
        }
        if run.len() > best.len() {
            best = run.clone();
        }
    }
    best
}

fn each_piece_carries_part(set: &Stems, pieces: &[usize], after: &[Stems]) -> bool {
    pieces.iter().all(|j| {
        let mut own = 0usize;
        for stem in after[*j].iter() {
            if set.contains(stem) && pieces.iter().all(|k| k == j || !after[*k].contains(stem)) {
                own += 1;
            }
        }
        own >= PIECE_OWN_STEMS
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BeforeStatus {
    Kept,
    Reworded,
    Split,
    Merged,
    Replaced,
    Cut,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AfterStatus {
    Matched,
    Replaced,
    Added,
    Short,
    New,
}

#[derive(Clone, Debug)]
pub(crate) struct AlignEntry {
    pub status: BeforeStatus,
    pub to: Vec<usize>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AfterEntry {
    pub status: AfterStatus,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub kept: usize,
    pub reworded: usize,
    pub split: usize,
    pub merged: usize,
    pub replaced: usize,
    pub cut: usize,
    pub added: usize,
}

pub(crate) struct Alignment {
    pub before: Vec<AlignEntry>,
    pub after: Vec<AfterEntry>,
    pub counts: Counts,
}

fn judge_before(
    set: &Stems,
    i: usize,
    counts: &[(usize, usize)],
    after: &[Stems],
    total: usize,
) -> AlignEntry {
    let mut best: Option<usize> = None;
    let mut best_shared = 0usize;
    let expected = (i as f64 / total.max(1) as f64) * after.len() as f64;
    let fits = |j: usize, shared: usize| {
        shared as f64 / set.len().max(1) as f64 >= KEPT_SHARE
            && (2 * shared) as f64 / (set.len() + after[j].len()) as f64 >= KEPT_DICE
    };
    let nearer =
        |j: usize, best: usize| (j as f64 - expected).abs() < (best as f64 - expected).abs();
    for &(j, shared) in counts {
        let take = match best {
            None => true,
            Some(best) => {
                if shared > best_shared {
                    true
                } else if shared == best_shared {
                    let j_fits = fits(j, shared);
                    let best_fits = fits(best, best_shared);
                    if j_fits && best_fits {
                        after[j].len() < after[best].len()
                            || (after[j].len() == after[best].len() && nearer(j, best))
                    } else if j_fits == best_fits {
                        nearer(j, best)
                    } else {
                        j_fits
                    }
                } else {
                    false
                }
            }
        };
        if take {
            best = Some(j);
            best_shared = shared;
        }
    }
    let Some(best) = best else {
        return AlignEntry {
            status: BeforeStatus::Cut,
            to: Vec::new(),
        };
    };
    let share = best_shared as f64 / set.len().max(1) as f64;
    let dice = (2 * best_shared) as f64 / (set.len() + after[best].len()) as f64;
    if share >= KEPT_SHARE && dice >= KEPT_DICE {
        return AlignEntry {
            status: BeforeStatus::Kept,
            to: vec![best],
        };
    }
    let pieces = split_pieces(counts, after);
    if pieces.len() >= 2 {
        let mut covered: HashSet<&str> = HashSet::new();
        for j in &pieces {
            for stem in after[*j].iter() {
                if set.contains(stem) {
                    covered.insert(stem.as_str());
                }
            }
        }
        if covered.len() as f64 / set.len().max(1) as f64 >= SPLIT_COVERAGE
            && each_piece_carries_part(set, &pieces, after)
        {
            return AlignEntry {
                status: BeforeStatus::Split,
                to: pieces,
            };
        }
    }
    let same_topic = best_shared >= SAME_TOPIC_STEMS
        && best_shared as f64 / after[best].len().max(1) as f64 >= SAME_TOPIC_SUPPORT;
    if share >= REWORDED_SHARE || same_topic {
        AlignEntry {
            status: BeforeStatus::Reworded,
            to: vec![best],
        }
    } else {
        AlignEntry {
            status: BeforeStatus::Cut,
            to: Vec::new(),
        }
    }
}

fn owners_of(entries: &[AlignEntry], before: &[Stems], after: &[Stems]) -> HashMap<usize, usize> {
    let mut owners = HashMap::new();
    for (i, entry) in entries.iter().enumerate() {
        if entry.status != BeforeStatus::Kept || entry.to.is_empty() {
            continue;
        }
        let j = entry.to[0];
        let mut shared = 0usize;
        for stem in before[i].iter() {
            if after[j].contains(stem) {
                shared += 1;
            }
        }
        if (2 * shared) as f64 / (before[i].len() + after[j].len()) as f64 >= OWNER_DICE {
            owners.insert(j, i);
        }
    }
    owners
}

/// Only a kept sentence anchors the matching of the other sentences. A reworded
/// or split sentence may point anywhere and would put the texts out of order.
fn kept_anchors(entries: &[AlignEntry]) -> Vec<(usize, usize)> {
    let kept: Vec<AlignEntry> = entries
        .iter()
        .map(|entry| AlignEntry {
            status: entry.status,
            to: if entry.status == BeforeStatus::Kept {
                entry.to.clone()
            } else {
                Vec::new()
            },
        })
        .collect();
    anchors_of(&kept)
}

fn anchors_of(entries: &[AlignEntry]) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        if let Some(j) = entry.to.first() {
            pairs.push((i, *j));
        }
    }
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<isize> = vec![-1; pairs.len()];
    for (k, &(_, j)) in pairs.iter().enumerate() {
        let mut low = 0usize;
        let mut high = tails.len();
        while low < high {
            let mid = (low + high) >> 1;
            if pairs[tails[mid]].1 < j {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low > 0 {
            prev[k] = tails[low - 1] as isize;
        }
        if low == tails.len() {
            tails.push(k);
        } else {
            tails[low] = k;
        }
    }
    let mut anchors = Vec::new();
    let mut k = tails.last().map_or(-1isize, |last| *last as isize);
    while k != -1 {
        anchors.push(pairs[k as usize]);
        k = prev[k as usize];
    }
    anchors.reverse();
    anchors
}

fn match_before(
    before: &[Stems],
    after: &[Stems],
    after_index: &HashMap<String, Vec<usize>>,
) -> Vec<AlignEntry> {
    let mut entries: Vec<AlignEntry> = before
        .iter()
        .enumerate()
        .map(|(i, set)| {
            if set.len() == 0 {
                AlignEntry {
                    status: BeforeStatus::Kept,
                    to: Vec::new(),
                }
            } else {
                judge_before(
                    set,
                    i,
                    &shared_counts(set, after_index),
                    after,
                    before.len(),
                )
            }
        })
        .collect();
    let owners = owners_of(&entries, before, after);
    let anchors = kept_anchors(&entries);
    let mut next = 0usize;
    for i in 0..entries.len() {
        if entries[i].status == BeforeStatus::Kept || before[i].len() == 0 {
            continue;
        }
        while next < anchors.len() && anchors[next].0 < i {
            next += 1;
        }
        let low: i64 = if next > 0 {
            anchors[next - 1].1 as i64
        } else {
            -1
        };
        let high: i64 = if next < anchors.len() {
            anchors[next].1 as i64
        } else {
            after.len() as i64
        };
        let inside: Vec<(usize, usize)> = shared_counts(&before[i], after_index)
            .into_iter()
            .filter(|(j, _)| {
                *j as i64 > low - SLACK
                    && (*j as i64) < high + SLACK
                    && owners.get(j).copied().unwrap_or(i) == i
            })
            .collect();
        entries[i] = judge_before(&before[i], i, &inside, after, before.len());
    }
    entries
}

fn support_of(set: &Stems, before: &[Stems], candidates: &HashSet<usize>) -> (usize, usize) {
    let mut single = 0usize;
    let mut joined = 0usize;
    for &start in candidates {
        let mut support: HashSet<&str> = HashSet::new();
        let mut i = start;
        while i < start + MAX_JOIN && candidates.contains(&i) {
            for stem in before[i].iter() {
                if set.contains(stem) {
                    support.insert(stem.as_str());
                }
            }
            if i == start {
                single = single.max(support.len());
            } else {
                joined = joined.max(support.len());
            }
            i += 1;
        }
    }
    (single, joined)
}

fn match_after(
    before: &[Stems],
    after: &[Stems],
    before_index: &HashMap<String, Vec<usize>>,
    before_entries: &[AlignEntry],
) -> Vec<AfterEntry> {
    let claimed: HashSet<usize> = before_entries
        .iter()
        .flat_map(|entry| entry.to.clone())
        .collect();
    let anchors = kept_anchors(before_entries);
    let mut next = 0usize;
    after
        .iter()
        .enumerate()
        .map(|(j, set)| {
            if claimed.contains(&j) {
                return AfterEntry {
                    status: AfterStatus::Matched,
                };
            }
            if set.len() < NEW_MIN_STEMS {
                return AfterEntry {
                    status: AfterStatus::Short,
                };
            }
            while next < anchors.len() && anchors[next].1 < j {
                next += 1;
            }
            let low: i64 = if next > 0 {
                anchors[next - 1].0 as i64
            } else {
                -1
            };
            let high: i64 = if next < anchors.len() {
                anchors[next].0 as i64
            } else {
                before.len() as i64
            };
            let candidates: HashSet<usize> = shared_counts(set, before_index)
                .into_iter()
                .filter(|(i, shared)| {
                    *shared >= 2 && (*i as i64) > low - SLACK && (*i as i64) < high + SLACK
                })
                .map(|(i, _)| i)
                .collect();
            let (single, joined) = support_of(set, before, &candidates);
            let matched = single as f64 / set.len() as f64 >= NEW_SUPPORT
                || joined as f64 / set.len() as f64 >= JOIN_SUPPORT;
            AfterEntry {
                status: if matched {
                    AfterStatus::Matched
                } else {
                    AfterStatus::New
                },
            }
        })
        .collect()
}

fn mark_merged(before: &mut [AlignEntry], stems_before: &[Stems], stems_after: &[Stems]) {
    let mut landing: Vec<(usize, Vec<usize>)> = Vec::new();
    for (i, entry) in before.iter().enumerate() {
        if !entry.to.is_empty()
            && (entry.status == BeforeStatus::Kept || entry.status == BeforeStatus::Reworded)
        {
            let j = entry.to[0];
            match landing.iter_mut().find(|(at, _)| *at == j) {
                Some((_, sources)) => sources.push(i),
                None => landing.push((j, vec![i])),
            }
        }
    }
    for (j, sources) in landing {
        if sources.len() < 2
            || !sources
                .iter()
                .all(|i| stems_after[j].len() > stems_before[*i].len())
        {
            continue;
        }
        for i in sources {
            before[i].status = BeforeStatus::Merged;
        }
    }
}

fn settle_gaps(
    before: &mut [AlignEntry],
    after: &mut [AfterEntry],
    stems_before: &[Stems],
    stems_after: &[Stems],
) {
    let shared_stems = |i: usize, j: usize| {
        let mut shared = 0usize;
        for stem in stems_after[j].iter() {
            if stems_before[i].contains(stem) {
                shared += 1;
            }
        }
        shared
    };
    let anchors = {
        let mut list = vec![(-1isize, -1isize)];
        list.extend(
            anchors_of(before)
                .into_iter()
                .map(|(i, j)| (i as isize, j as isize)),
        );
        list.push((before.len() as isize, after.len() as isize));
        list
    };
    for k in 0..anchors.len().saturating_sub(1) {
        let (i0, j0) = anchors[k];
        let (i1, j1) = anchors[k + 1];
        let mut open: Vec<usize> = Vec::new();
        for i in (i0 + 1)..i1 {
            if before[i as usize].status == BeforeStatus::Cut {
                open.push(i as usize);
            }
        }
        for j in (j0 + 1)..j1 {
            let j = j as usize;
            if after[j].status != AfterStatus::New {
                continue;
            }
            let mut best: Option<usize> = None;
            let mut best_shared = REPLACED_SHARED_STEMS - 1;
            for &i in &open {
                let shared = shared_stems(i, j);
                if shared > best_shared {
                    best = Some(i);
                    best_shared = shared;
                }
            }
            let Some(best) = best else {
                after[j].status = AfterStatus::Added;
                continue;
            };
            if let Some(at) = open.iter().position(|i| *i == best) {
                open.remove(at);
            }
            before[best].status = BeforeStatus::Replaced;
            before[best].to = vec![j];
            after[j].status = AfterStatus::Replaced;
        }
    }
}

fn pair_wordless(
    before: &mut [AlignEntry],
    after: &mut [AfterEntry],
    stems_before: &[Stems],
    stems_after: &[Stems],
) {
    let from: Vec<usize> = (0..before.len())
        .filter(|i| stems_before[*i].len() == 0 && before[*i].to.is_empty())
        .collect();
    let into: Vec<usize> = (0..after.len())
        .filter(|j| stems_after[*j].len() == 0 && after[*j].status == AfterStatus::Short)
        .collect();
    if from.len() != into.len() {
        return;
    }
    for (k, i) in from.into_iter().enumerate() {
        let j = into[k];
        before[i].to = vec![j];
        after[j].status = AfterStatus::Matched;
    }
}

pub(crate) fn align_sentences(before_sentences: &[&str], after_sentences: &[&str]) -> Alignment {
    let stems_before: Vec<Stems> = before_sentences.iter().map(|s| content_stems(s)).collect();
    let stems_after: Vec<Stems> = after_sentences.iter().map(|s| content_stems(s)).collect();
    let before_index = inverted(&stems_before);
    let after_index = inverted(&stems_after);
    let mut before = match_before(&stems_before, &stems_after, &after_index);
    let mut after = match_after(&stems_before, &stems_after, &before_index, &before);
    pair_wordless(&mut before, &mut after, &stems_before, &stems_after);
    mark_merged(&mut before, &stems_before, &stems_after);
    settle_gaps(&mut before, &mut after, &stems_before, &stems_after);
    let mut counts = Counts::default();
    for entry in &before {
        match entry.status {
            BeforeStatus::Kept => counts.kept += 1,
            BeforeStatus::Reworded => counts.reworded += 1,
            BeforeStatus::Split => counts.split += 1,
            BeforeStatus::Merged => counts.merged += 1,
            BeforeStatus::Replaced => counts.replaced += 1,
            BeforeStatus::Cut => counts.cut += 1,
        }
    }
    for entry in &after {
        if entry.status == AfterStatus::Added {
            counts.added += 1;
        }
    }
    Alignment {
        before,
        after,
        counts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reworded_sentence_does_not_anchor_matching() {
        let entries = [
            AlignEntry {
                status: BeforeStatus::Reworded,
                to: vec![0],
            },
            AlignEntry {
                status: BeforeStatus::Kept,
                to: vec![1],
            },
        ];
        assert_eq!(kept_anchors(&entries), vec![(1, 1)]);
    }
}
