// Modified for Distill by Samuel Fajreldines, 2026.
//! Words that decide what a rule says: modals and opposite pairs
//! (upstream `lib/strength.mjs`).

use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

use super::markdown::code_spans;
use super::voice::Collector;

const CLASSES: [(&str, &str); 5] = [
    (
        "forbidden",
        r"(?-u:\b)(?:must|shall|may)\s+not(?-u:\b)|(?-u:\b)mustn['’]t(?-u:\b)|(?-u:\b)shan['’]t(?-u:\b)|(?-u:\b)(?:is|are)\s+not\s+(?:allowed|permitted)\s+to(?-u:\b)|(?-u:\b)cannot(?-u:\b)|(?-u:\b)can\s+not(?-u:\b)|(?-u:\b)can['’]t(?-u:\b)",
    ),
    (
        "discouraged",
        r"(?-u:\b)should\s+not(?-u:\b)|(?-u:\b)shouldn['’]t(?-u:\b)|(?-u:\b)ought\s+not\s+to(?-u:\b)",
    ),
    (
        "required",
        r"(?-u:\b)must(?-u:\b)|(?-u:\b)shall(?-u:\b)|(?-u:\b)(?:have|has|had)\s+to(?-u:\b)|(?-u:\b)needs?\s+to(?-u:\b)|(?-u:\b)required\s+to(?-u:\b)",
    ),
    (
        "recommended",
        r"(?-u:\b)should(?-u:\b)|(?-u:\b)ought\s+to(?-u:\b)|(?-u:\b)had\s+better(?-u:\b)",
    ),
    (
        "permitted",
        r"(?-u:\b)may(?-u:\b)|(?-u:\b)can(?-u:\b)|(?-u:\b)(?:allowed|permitted)\s+to(?-u:\b)",
    ),
];

const OPPOSITES: &[(&str, &str)] = &[
    (
        "fail fails failed failing failure failures unsuccessful unsuccessfully",
        "succeed succeeds succeeded succeeding success successes successful successfully",
    ),
    (
        "enable enables enabled enabling allow allows allowed allowing permit permits permitted accept accepts accepted accepting approve approves approved approving turnon",
        "disable disables disabled disabling disallow disallows disallowed forbid forbids forbidden prohibit prohibits prohibited deny denies denied reject rejects rejected rejecting refuse refuses refused blocked turnoff",
    ),
    (
        "increase increases increased increasing raise raises raised raising grow grows grew growing rise rises rose",
        "decrease decreases decreased decreasing reduce reduces reduced reducing lowers lowered shrink shrinks shrank fall falls fell",
    ),
    (
        "above over exceed exceeds exceeded more greater higher larger bigger longer atleast minimum",
        "below under fewer less lower smaller shorter atmost maximum",
    ),
    ("before prior earlier", "after later"),
    (
        "start starts started begin begins began",
        "stop stops stopped halt halts halted",
    ),
    ("open opens opened opening", "close closes closed closing"),
    (
        "add adds added adding insert inserts inserted include includes included including",
        "remove removes removed removing delete deletes deleted deleting exclude excludes excluded excluding",
    ),
    (
        "show shows showed shown display displays displayed reveal reveals revealed",
        "hide hides hid hidden conceal conceals concealed",
    ),
    ("true", "false"),
    ("required mandatory", "optional"),
    ("valid", "invalid"),
    ("available", "unavailable"),
    ("supported", "unsupported"),
    ("secure", "insecure"),
    ("safe", "unsafe"),
    ("active", "inactive"),
    ("possible", "impossible"),
    ("public", "private"),
    ("visible", "invisible"),
    ("lock locks locked", "unlock unlocks unlocked"),
    ("encrypt encrypts encrypted", "decrypt decrypts decrypted"),
    ("upload uploads uploaded", "download downloads downloaded"),
    ("import imports imported", "export exports exported"),
    ("send sends sent", "receive receives received"),
    ("buy buys bought", "sell sells sold"),
    ("push pushes pushed", "pull pulls pulled"),
    ("win wins won", "lose loses lost"),
    ("incoming inbound", "outgoing outbound"),
    ("inside", "outside"),
    ("internal", "external"),
    ("local", "remote"),
    ("faster quicker", "slower"),
    ("same", "different"),
];

fn word_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{L}\p{N}]+(?:['’]\p{L}+)?").unwrap())
}

fn sides() -> &'static std::collections::HashMap<&'static str, (usize, usize)> {
    static SIDES: OnceLock<std::collections::HashMap<&'static str, (usize, usize)>> =
        OnceLock::new();
    SIDES.get_or_init(|| {
        let mut map = std::collections::HashMap::new();
        for (pair, (first, second)) in OPPOSITES.iter().enumerate() {
            for word in first.split_whitespace() {
                map.insert(word, (pair, 0));
            }
            for word in second.split_whitespace() {
                map.insert(word, (pair, 1));
            }
        }
        map
    })
}

fn phrase_regexes() -> &'static [(Regex, &'static str)] {
    static RE: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            (r"(?-u:\b)at\s+least(?-u:\b)", "atleast"),
            (r"(?-u:\b)at\s+most(?-u:\b)", "atmost"),
            (
                r"(?-u:\b)(?:turn|turns|turned|turning|switch|switches|switched|switching)\s+on(?-u:\b)",
                "turnon",
            ),
            (
                r"(?-u:\b)(?:turn|turns|turned|turning|switch|switches|switched|switching)\s+off(?-u:\b)",
                "turnoff",
            ),
        ]
        .iter()
        .map(|(source, word)| {
            (
                RegexBuilder::new(source)
                    .case_insensitive(true)
                    .build()
                    .unwrap(),
                *word,
            )
        })
        .collect()
    })
}

fn plain_of(text: &str) -> String {
    static URL: OnceLock<Regex> = OnceLock::new();
    let url = URL.get_or_init(|| Regex::new(r#"https?://[^\s)\]>"'|]+"#).unwrap());
    let without_url = url.replace_all(text, " ");
    let mut out = without_url.into_owned();
    for (start, end) in code_spans(&out) {
        out.replace_range(start..end, " ");
    }
    for (regex, word) in phrase_regexes() {
        out = regex.replace_all(&out, *word).into_owned();
    }
    out
}

#[derive(Clone, Debug)]
pub(crate) struct Modal {
    pub name: &'static str,
    pub word: String,
}

fn class_regexes() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        CLASSES
            .iter()
            .map(|(_, source)| {
                RegexBuilder::new(source)
                    .case_insensitive(true)
                    .build()
                    .unwrap()
            })
            .collect()
    })
}

fn modal_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let body = CLASSES
            .iter()
            .map(|(_, source)| format!("(?:{source})"))
            .collect::<Vec<_>>()
            .join("|");
        RegexBuilder::new(&body)
            .case_insensitive(true)
            .build()
            .unwrap()
    })
}

fn class_of(word: &str) -> Option<&'static str> {
    class_regexes()
        .iter()
        .enumerate()
        .find(|(_, regex)| {
            regex
                .find(word)
                .is_some_and(|m| m.start() == 0 && m.end() == word.len())
        })
        .map(|(index, _)| CLASSES[index].0)
}

fn is_month(text: &str, start: usize, word: &str) -> bool {
    if word != "May" {
        return false;
    }
    let after: String = text[start + 3..].chars().take(5).collect();
    if after.chars().next().is_some_and(|c| c.is_whitespace())
        && after
            .chars()
            .find(|c| !c.is_whitespace())
            .is_some_and(|c| c.is_ascii_digit())
    {
        return true;
    }
    let before: String = text[..start]
        .chars()
        .rev()
        .take(16)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    static BEFORE: OnceLock<Regex> = OnceLock::new();
    let before_re = BEFORE.get_or_init(|| {
        RegexBuilder::new(
            r"(?-u:\b)(?:in|on|of|since|until|by|from|during|last|next|early|late|mid|through|every)\s+$",
        )
        .case_insensitive(true)
        .build()
        .unwrap()
    });
    before_re.is_match(&before)
}

fn modals_of(text: &str) -> Vec<Modal> {
    let plain = plain_of(text);
    let mut modals = Vec::new();
    for m in modal_regex().find_iter(&plain) {
        let word = m.as_str().to_lowercase();
        let word = word.split_whitespace().collect::<Vec<_>>().join(" ");
        if is_month(&plain, m.start(), m.as_str()) {
            continue;
        }
        if let Some(name) = class_of(m.as_str()) {
            modals.push(Modal { name, word });
        }
    }
    modals
}

#[derive(Clone, Debug)]
pub(crate) struct Opposite {
    pub pair: usize,
    pub side: usize,
    pub word: String,
}

fn negator(word: &str) -> bool {
    matches!(
        word,
        "not" | "no" | "never" | "cannot" | "neither" | "nor" | "unable"
    ) || word.ends_with("n't")
        || word.ends_with("n’t")
}

fn opposites_of(text: &str) -> Vec<Opposite> {
    let plain = plain_of(text);
    let words: Vec<String> = word_regex()
        .find_iter(&plain.to_lowercase())
        .map(|m| m.as_str().to_owned())
        .collect();
    let mut found = Vec::new();
    for (k, word) in words.iter().enumerate() {
        let Some(&(pair, side)) = sides().get(word.as_str()) else {
            continue;
        };
        let start = k.saturating_sub(2);
        let negated = words[start..k].iter().any(|before| negator(before))
            || (k > 0 && words[k - 1] == "without");
        found.push(Opposite {
            pair,
            side: if negated { 1 - side } else { side },
            word: if negated {
                format!("not {word}")
            } else {
                word.clone()
            },
        });
    }
    found
}

pub(crate) struct RuleWords {
    pub modals: Vec<Modal>,
    pub opposites: Vec<Opposite>,
}

pub(crate) fn rule_words_of(text: &str) -> RuleWords {
    RuleWords {
        modals: modals_of(text),
        opposites: opposites_of(text),
    }
}

fn quoted(words: Vec<&str>) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for word in words {
        if !seen.contains(&word) {
            seen.push(word);
        }
    }
    seen.iter()
        .take(4)
        .map(|word| format!("\"{word}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn modal_change(had: &[Modal], has: &[Modal]) -> Option<(String, String)> {
    let mut room: Vec<(&str, Vec<&Modal>)> = Vec::new();
    for modal in had {
        match room.iter_mut().find(|(name, _)| *name == modal.name) {
            Some((_, list)) => list.push(modal),
            None => room.push((modal.name, vec![modal])),
        }
    }
    let mut arrived: Vec<&Modal> = Vec::new();
    for modal in has {
        match room.iter_mut().find(|(name, _)| *name == modal.name) {
            Some((_, list)) if !list.is_empty() => {
                list.pop();
            }
            _ => arrived.push(modal),
        }
    }
    let left: Vec<&Modal> = room.into_iter().flat_map(|(_, list)| list).collect();
    if left.is_empty() || arrived.is_empty() {
        return None;
    }
    Some((
        quoted(left.iter().map(|modal| modal.word.as_str()).collect()),
        quoted(arrived.iter().map(|modal| modal.word.as_str()).collect()),
    ))
}

fn opposite_changes(had: &[Opposite], has: &[Opposite]) -> Vec<(String, String)> {
    let alone = |words: &[Opposite], pair: usize| {
        let sides: Vec<usize> = words
            .iter()
            .filter(|word| word.pair == pair)
            .map(|word| word.side)
            .collect();
        let mut unique: Vec<usize> = Vec::new();
        for side in sides {
            if !unique.contains(&side) {
                unique.push(side);
            }
        }
        (unique.len() == 1).then(|| unique[0])
    };
    let mut changes = Vec::new();
    let mut pairs: Vec<usize> = Vec::new();
    for word in had {
        if !pairs.contains(&word.pair) {
            pairs.push(word.pair);
        }
    }
    for pair in pairs {
        let Some(was) = alone(had, pair) else {
            continue;
        };
        let arrived = has
            .iter()
            .find(|word| word.pair == pair && word.side != was);
        let left = had.iter().filter(|word| word.pair == pair).count()
            > has
                .iter()
                .filter(|word| word.pair == pair && word.side == was)
                .count();
        let (Some(arrived), true) = (arrived, left) else {
            continue;
        };
        let before = had.iter().find(|word| word.pair == pair).unwrap();
        changes.push((before.word.clone(), arrived.word.clone()));
    }
    changes
}

pub(crate) fn rule_changes(
    had: &RuleWords,
    has: &RuleWords,
    collector: &mut dyn Collector,
    location: &str,
) {
    if let Some((was, now)) = modal_change(&had.modals, &has.modals) {
        collector.warn(
            "modal-changed",
            format!(
                "how strongly a rule binds changed: {location} says {was}, and its rewrite says {now}. \"must\" requires, \"should\" recommends and \"may\" permits, so the rule may now bind someone else or bind less"
            ),
        );
    }
    let opposites = opposite_changes(&had.opposites, &has.opposites);
    if !opposites.is_empty() {
        let was = quoted(opposites.iter().map(|(was, _)| was.as_str()).collect());
        let now = quoted(opposites.iter().map(|(_, now)| now.as_str()).collect());
        collector.warn(
            "opposite-word",
            format!(
                "a word now says the opposite: {location} uses {was}, and its rewrite uses {now}. Check that the rewrite still means what the original means"
            ),
        );
    }
}

pub(crate) fn swapped_modals(was: &[Modal], now: &[Modal]) -> Option<(String, String)> {
    if was.len() < 2 || was.len() != now.len() {
        return None;
    }
    let same = was
        .iter()
        .zip(now)
        .all(|(left, right)| left.name == right.name);
    let mut was_names: Vec<&str> = was.iter().map(|modal| modal.name).collect();
    let mut now_names: Vec<&str> = now.iter().map(|modal| modal.name).collect();
    was_names.sort_unstable();
    now_names.sort_unstable();
    if same || was_names != now_names {
        return None;
    }
    Some((
        quoted(was.iter().map(|modal| modal.word.as_str()).collect()),
        quoted(now.iter().map(|modal| modal.word.as_str()).collect()),
    ))
}

#[cfg(test)]
mod tests {
    use super::rule_words_of;

    #[test]
    fn a_code_span_is_one_space_for_the_may_check() {
        assert!(rule_words_of("May `a` 5 work.").modals.is_empty());
    }

    #[test]
    fn faster_and_slower_form_an_opposite_pair() {
        let words = rule_words_of("faster slower");
        assert_eq!(words.opposites.len(), 2);
        assert_eq!(words.opposites[0].pair, words.opposites[1].pair);
        assert_ne!(words.opposites[0].side, words.opposites[1].side);
    }

    #[test]
    fn month_after_multibyte_window_does_not_panic() {
        let words = rule_words_of("Café latte is hot. May contain milk.");
        assert_eq!(words.modals.len(), 1);
        assert_eq!(words.modals[0].name, "permitted");
    }

    #[test]
    fn month_after_multibyte_window_still_reads_as_a_date() {
        let words = rule_words_of("Résumé review since May would work.");
        assert!(words.modals.is_empty());
    }
}
