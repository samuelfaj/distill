// Modified for Distill by Samuel Fajreldines, 2026.
//! The stock-vocabulary data and the plain-word lists (upstream `lib/vocab.mjs`).

use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy)]
enum Follow {
    Any,
    Required(&'static [&'static str]),
    Forbidden(&'static [&'static str]),
    ForbiddenBounded(&'static [&'static str]),
    NotPreceded(&'static [&'static str]),
}

struct Entry {
    tier: &'static str,
    pattern: &'static str,
    skip: &'static [&'static str],
    follow: Follow,
}

const fn entry(tier: &'static str, pattern: &'static str) -> Entry {
    Entry {
        tier,
        pattern,
        skip: &[],
        follow: Follow::Any,
    }
}

const fn skipped(
    tier: &'static str,
    pattern: &'static str,
    skip: &'static [&'static str],
) -> Entry {
    Entry {
        tier,
        pattern,
        skip,
        follow: Follow::Any,
    }
}

const fn follow(
    tier: &'static str,
    pattern: &'static str,
    words: &'static [&'static str],
) -> Entry {
    Entry {
        tier,
        pattern,
        skip: &[],
        follow: Follow::Required(words),
    }
}

const fn forbid(
    tier: &'static str,
    pattern: &'static str,
    words: &'static [&'static str],
) -> Entry {
    Entry {
        tier,
        pattern,
        skip: &[],
        follow: Follow::Forbidden(words),
    }
}

const fn forbid_bounded(
    tier: &'static str,
    pattern: &'static str,
    words: &'static [&'static str],
) -> Entry {
    Entry {
        tier,
        pattern,
        skip: &[],
        follow: Follow::ForbiddenBounded(words),
    }
}

const fn not_preceded(pattern: &'static str, words: &'static [&'static str]) -> Entry {
    Entry {
        tier: "medium",
        pattern,
        skip: &[],
        follow: Follow::NotPreceded(words),
    }
}

const DELVE_WORDS: &[&str] = &["into", "deeper", "deep", "further", "in"];
const SIGNIFICANCE_WORDS: &[&str] = &[
    "the",
    "its",
    "their",
    "his",
    "her",
    "how",
    "that",
    "a",
    "an",
    "our",
    "your",
    "this",
    "these",
    "those",
    "just",
    "not",
    "both",
    "each",
    "every",
    "all",
    "what",
    "why",
    "importance",
    "need",
    "significance",
    "value",
];
const UNLEASH_WORDS: &[&str] = &[
    "the",
    "your",
    "its",
    "their",
    "our",
    "a",
    "an",
    "new",
    "full",
    "more",
    "true",
    "every",
    "all",
    "his",
    "her",
    "this",
    "these",
    "those",
    "hidden",
    "creativity",
    "potential",
    "power",
];
const LANDSCAPE_WORDS: &[&str] = &[
    "mode",
    "orientation",
    "layout",
    "format",
    "view",
    "photo(?-u:\\w*)",
    "paint(?-u:\\w*)",
    "architect(?-u:\\w*)",
    "design(?-u:\\w*)",
];
const FOSTER_WORDS: &[&str] = &[
    "care", "child", "children", "home", "homes", "parent", "parents", "family", "mother",
    "father", "kid", "kids", "carer", "carers",
];
const HARNESS_WORDS: &[&str] = &[
    "test",
    "safety",
    "wiring",
    "climbing",
    "dog",
    "horse",
    "cable",
    "seat",
    "parachute",
];

#[rustfmt::skip]
const VOCAB: &[Entry] = &[
    follow("strong", r"delv(?:e|es|ed|ing)", DELVE_WORDS),
    entry("strong", r"tapestr(?:y|ies)"),
    entry("strong", r"testament"),
    entry("strong", r"pivotal"),
    entry("strong", r"intricac(?:y|ies)"),
    entry("strong", r"intricate(?:ly)?"),
    entry("strong", r"meticulous(?:ly)?"),
    entry("strong", r"multifaceted"),
    follow("strong", r"underscor(?:e|es|ed|ing)", SIGNIFICANCE_WORDS),
    entry("strong", r"showcas(?:e|es|ed|ing)"),
    entry("strong", r"vibrant"),
    entry("strong", r"bustling"),
    entry("strong", r"nestled"),
    entry("strong", r"groundbreaking"),
    entry("strong", r"renowned"),
    entry("strong", r"seamless(?:ly)?"),
    entry("strong", r"plethora"),
    entry("strong", r"myriad"),
    entry("strong", r"beacon"),
    entry("strong", r"cornerstone"),
    entry("strong", r"paramount"),
    entry("strong", r"game[- ]chang(?:er|ers|ing)"),
    follow("strong", r"unleash(?:es|ed|ing)?", UNLEASH_WORDS),
    entry("strong", r"supercharg(?:e|es|ed|ing)"),
    entry("strong", r"revolutioniz(?:e|es|ed|ing)"),
    entry("strong", r"empower(?:s|ed|ing|ment)?"),
    entry("strong", r"treasure trove"),
    entry("strong", r"ever[- ](?:evolving|changing|shifting)"),
    entry("medium", r"robust(?:ness)?"),
    entry("medium", r"cutting[- ]edge"),
    entry("medium", r"state[- ]of[- ]the[- ]art"),
    entry("medium", r"best[- ]in[- ]class"),
    entry("medium", r"world[- ]class"),
    entry("medium", r"holistic(?:ally)?"),
    entry("medium", r"synerg(?:y|ies)"),
    entry("medium", r"transformative"),
    entry("medium", r"indispensable"),
    entry("medium", r"unwavering"),
    entry("medium", r"deep[- ]dive"),
    entry("medium", r"additionally"),
    entry("medium", r"moreover"),
    entry("medium", r"furthermore"),
    entry("medium", r"crucial(?:ly)?"),
    entry("medium", r"enhanc(?:e|es|ed|ing|ement|ements)"),
    entry("medium", r"leverag(?:e|es|ed|ing)"),
    entry("medium", r"utili[sz](?:e|es|ed|ing|ation)"),
    entry("medium", r"comprehensive(?:ly)?"),
    entry("medium", r"streamlin(?:e|es|ed|ing)"),
    forbid("medium", r"landscape", LANDSCAPE_WORDS),
    skipped("medium", r"realm", &["narrative", "ui"]),
    entry("medium", r"enduring"),
    entry("medium", r"interplay"),
    entry("medium", r"bolster(?:s|ed|ing)?"),
    entry("medium", r"garner(?:s|ed|ing)?"),
    entry("medium", r"align(?:s|ed|ing)? with"),
    entry("medium", r"emphasi[sz](?:e|es|ed|ing)"),
    entry("medium", r"valuable"),
    entry("medium", r"notabl(?:y|e)"),
    entry("medium", r"ultimately"),
    forbid_bounded("medium", r"foster(?:s|ed|ing)?", FOSTER_WORDS),
    not_preceded(r"harness(?:es|ed|ing)?", HARNESS_WORDS),
    entry("medium", r"prioriti[sz](?:e|es|ed|ing)"),
    skipped("medium", r"unlock(?:s|ed|ing)? (?:the |your |its |their |new |full |hidden )?(?:potential|power|value|insights?|possibilities|opportunit(?-u:\w)+|secrets?|growth|creativity|success|benefits|capabilit(?-u:\w)+)", &["ui", "narrative"]),
    skipped("medium", r"elevat(?:e|es|ed|ing) (?:your|the|our|their|its|his|her) (?:(?-u:\w)+ )?(?:experience|game|brand|workflow|productivity|content|business|skills?|performance|presence|strategy|understanding|standards?|quality|efforts?|work)", &["narrative"]),
    skipped("medium", r"navigat(?:e|es|ed|ing) (?:the |this |these |those |your |through )?(?:complex(?-u:\w)*|challeng(?-u:\w)*|landscape|world|waters|maze|nuances?|intricac(?-u:\w)+|ever|changing|uncertain(?-u:\w)*|difficult(?-u:\w)*|journey|terrain|labyrinth)", &["ui"]),
    entry("soft", r"practical"),
    entry("soft", r"steady"),
    entry("soft", r"clearer"),
    entry("soft", r"dependable"),
    entry("soft", r"quietly"),
    entry("soft", r"universally"),
    entry("soft", r"echoed"),
    skipped("soft", r"rich", &["ui"]),
    entry("soft", r"diverse"),
    entry("soft", r"profound"),
    entry("soft", r"significant(?:ly)?"),
    entry("soft", r"key (?:role|factor|insights?|aspects?|components?|takeaways?|considerations?|elements?)"),
];

#[derive(Clone)]
enum FollowCompiled {
    Any,
    Required(String),
    Forbidden(String),
    ForbiddenBounded(String),
    NotPreceded(&'static [&'static str]),
}

pub struct Compiled {
    pub tier: &'static str,
    pattern: Regex,
    follow: FollowCompiled,
}

fn compile_vocab(profile: &str) -> Vec<Compiled> {
    let mut compiled = Vec::new();
    for entry in VOCAB {
        if entry.skip.contains(&profile) {
            continue;
        }
        let source = format!(r"(?-u:\b){}(?-u:\b)", entry.pattern);
        let pattern = RegexBuilder::new(&source)
            .case_insensitive(true)
            .build()
            .expect("vocab pattern");
        let follow = match entry.follow {
            Follow::Any => FollowCompiled::Any,
            Follow::Required(words) => {
                FollowCompiled::Required(format!("^ (?:{})(?-u:\\b)", words.join("|")))
            }
            Follow::Forbidden(words) => {
                FollowCompiled::Forbidden(format!("^ (?:{})", words.join("|")))
            }
            Follow::ForbiddenBounded(words) => {
                FollowCompiled::ForbiddenBounded(format!("^ (?:{})(?-u:\\b)", words.join("|")))
            }
            Follow::NotPreceded(words) => FollowCompiled::NotPreceded(words),
        };
        compiled.push(Compiled {
            tier: entry.tier,
            pattern,
            follow,
        });
    }
    compiled
}

pub struct Found {
    pub tier: &'static str,
    pub index: usize,
    pub length: usize,
    pub word: String,
}

pub fn find_vocab(text: &str, profile: &str) -> Vec<Found> {
    let compiled = compiled_cache(profile);
    let mut found = Vec::new();
    for entry in compiled {
        for m in entry.pattern.find_iter(text) {
            if is_name_use(text, m.start()) {
                continue;
            }
            if !follow_ok(text, m.start(), m.end(), entry) {
                continue;
            }
            found.push(Found {
                tier: entry.tier,
                index: m.start(),
                length: m.len(),
                word: m.as_str().to_lowercase(),
            });
        }
    }
    found.sort_by(|a, b| a.index.cmp(&b.index).then(b.length.cmp(&a.length)));
    let mut kept: Vec<Found> = Vec::new();
    let mut end = 0usize;
    let mut started = false;
    for item in found {
        if started && item.index < end {
            continue;
        }
        started = true;
        end = item.index + item.length;
        kept.push(item);
    }
    kept
}

fn follow_ok(text: &str, start: usize, end: usize, entry: &Compiled) -> bool {
    let suffix = &text[end..];
    match &entry.follow {
        FollowCompiled::Any => true,
        FollowCompiled::Required(pattern) => lookahead_match(pattern, suffix),
        FollowCompiled::Forbidden(pattern) => !lookahead_match(pattern, suffix),
        FollowCompiled::ForbiddenBounded(pattern) => !lookahead_match(pattern, suffix),
        FollowCompiled::NotPreceded(words) => {
            let prefix = &text[..start];
            !words.iter().any(|word| {
                let needle = format!("{word} ");
                let Some(tail) = prefix
                    .len()
                    .checked_sub(needle.len())
                    .and_then(|at| prefix.get(at..))
                else {
                    return false;
                };
                if !tail.eq_ignore_ascii_case(&needle) {
                    return false;
                }
                let start = prefix.len() - needle.len();
                start == 0
                    || prefix[..start]
                        .chars()
                        .last()
                        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
            })
        }
    }
}

fn lookahead_match(pattern: &str, suffix: &str) -> bool {
    static CACHE: OnceLock<std::sync::Mutex<Vec<(String, Regex)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let mut guard = cache.lock().expect("lookahead cache");
    if let Some((_, re)) = guard.iter().find(|(source, _)| source == pattern) {
        return re.is_match(suffix);
    }
    let re = RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .expect("lookahead pattern");
    let found = re.is_match(suffix);
    guard.push((pattern.to_owned(), re));
    found
}

fn compiled_cache(profile: &str) -> &'static [Compiled] {
    static CACHE: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, &'static [Compiled]>>,
    > = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = cache.lock().expect("vocab cache");
    if let Some(compiled) = guard.get(profile) {
        return compiled;
    }
    let compiled: &'static [Compiled] = Box::leak(compile_vocab(profile).into_boxed_slice());
    guard.insert(profile.to_owned(), compiled);
    compiled
}

fn is_name_use(text: &str, index: usize) -> bool {
    let Some(first) = text[index..].chars().next() else {
        return false;
    };
    if !first.is_uppercase() {
        return false;
    }
    let prefix: String = text[..index]
        .chars()
        .rev()
        .take(40)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let trimmed = prefix.trim_end();
    matches!(
        trimmed.chars().last(),
        Some(c) if c.is_lowercase() || c.is_numeric() || c == ','
    )
}

// ---- plain words and phrases ----

pub const PLAIN_WORDS: &[(&str, &str)] = &[
    ("utilize", "use"),
    ("utilise", "use"),
    ("utilizes", "uses"),
    ("utilizing", "using"),
    ("utilization", "use"),
    ("leverage", "use"),
    ("leverages", "uses"),
    ("leveraging", "using"),
    ("commence", "start"),
    ("commences", "starts"),
    ("initiate", "start"),
    ("initiates", "starts"),
    ("terminate", "end"),
    ("terminates", "ends"),
    ("endeavor", "try"),
    ("endeavour", "try"),
    ("facilitate", "help"),
    ("facilitates", "helps"),
    ("demonstrate", "show"),
    ("demonstrates", "shows"),
    ("subsequently", "then"),
    ("numerous", "many"),
    ("assist", "help"),
    ("assists", "helps"),
    ("obtain", "get"),
    ("obtains", "gets"),
    ("ascertain", "find out"),
    ("necessitate", "need"),
    ("necessitates", "needs"),
    ("whilst", "while"),
    ("amongst", "among"),
    ("optimal", "best"),
    ("regarding", "about"),
    ("prior to", "before"),
    ("subsequent to", "after"),
    ("in conjunction with", "with"),
    ("in the event that", "if"),
    ("with regard to", "about"),
    ("with respect to", "about"),
    ("in regard to", "about"),
    ("pertaining to", "about"),
    ("the majority of", "most"),
    ("in close proximity to", "near"),
    ("in the vicinity of", "near"),
];

pub const WORDY_PHRASES: &[(&str, &str)] = &[
    ("in order to", "to"),
    ("so as to", "to"),
    ("due to the fact that", "because"),
    ("owing to the fact that", "because"),
    ("in spite of the fact that", "although"),
    ("despite the fact that", "although"),
    ("at this point in time", "now"),
    ("at the present time", "now"),
    ("at the present moment", "now"),
    ("in the near future", "soon"),
    ("until such time as", "until"),
    ("has the ability to", "can"),
    ("have the ability to", "can"),
    ("is able to", "can"),
    ("are able to", "can"),
    ("is capable of", "can"),
    ("for the purpose of", "for, to"),
    (
        "on a (?:daily|weekly|monthly|yearly|regular|consistent|continual|continuous) basis",
        "daily, weekly, often, regularly",
    ),
    ("whether or not", "whether"),
    ("as a result of", "because of"),
    ("with the exception of", "except"),
    ("each and every", "each"),
    ("first and foremost", "first"),
    ("at all times", "always"),
    ("a wide (?:range|variety|array) of", "many"),
    ("a (?:large|great|significant) number of", "many"),
    ("take(?:s|n)? into (?:consideration|account)", "consider"),
    ("make(?:s)? use of", "use"),
    ("give(?:s)? consideration to", "consider"),
    ("come(?:s)? to the conclusion", "conclude"),
    (
        "it is (?:important|worth|essential|crucial) to (?:note|mention|remember|understand|recognize) that",
        "(delete)",
    ),
    ("it should be noted that", "(delete)"),
    ("it (?:goes|went) without saying that", "(delete)"),
    ("needless to say", "(delete)"),
    ("at the end of the day", "(delete)"),
    ("(?:going|moving) forward", "(delete)"),
    ("when it comes to", "for, with, about"),
    ("in terms of", "(rephrase)"),
    ("the fact that", "(rephrase)"),
];

pub const NOMINALIZATIONS: &[(&str, &str)] = &[
    ("decision", "decide"),
    ("analysis", "analyze"),
    ("attempt", "try"),
    ("assessment", "assess"),
    ("evaluation", "evaluate"),
    ("investigation", "investigate"),
    ("determination", "determine"),
    ("improvement", "improve"),
    ("adjustment", "adjust"),
    ("modification", "change"),
    ("selection", "select"),
    ("comparison", "compare"),
    ("contribution", "contribute"),
    ("consideration", "consider"),
    ("discussion", "discuss"),
    ("examination", "examine"),
    ("revision", "revise"),
    ("implementation", "implement"),
    ("explanation", "explain"),
    ("recommendation", "recommend"),
    ("conclusion", "conclude"),
    ("distinction", "distinguish"),
];

pub const IDIOMS: &[&str] = &[
    "low[- ]hanging fruit",
    "move the needle",
    "circle back",
    "touch base",
    "think outside the box",
    "hit the ground running",
    "boil the ocean",
    "paradigm shift",
    "win[- ]win",
    "on the same page",
    "tip of the iceberg",
    "silver bullet",
    "piece of cake",
    "ballpark (?:figure|estimate)",
    "drink from the firehose",
    "take it offline",
    "bring to the table",
    "reach out to",
    "loop in",
];

pub fn nominalization(noun: &str) -> Option<&'static str> {
    NOMINALIZATIONS
        .iter()
        .find(|(key, _)| *key == noun)
        .map(|(_, verb)| *verb)
}

#[cfg(test)]
mod tests {
    use super::find_vocab;

    #[test]
    fn harness_after_a_test_word_is_not_stock_vocabulary() {
        for text in ["We leverage a test harness.", "We leverage a TEST harness."] {
            let found = find_vocab(text, "docs");
            assert!(!found.iter().any(|f| f.word == "harness"), "{text}");
        }
    }

    #[test]
    fn foster_is_flagged_before_a_word_that_only_starts_with_a_care_word() {
        let found = find_vocab(
            "We leverage the program to foster careers for graduates.",
            "docs",
        );
        assert!(found.iter().any(|f| f.word == "foster"));
        let care = find_vocab("They foster care for children.", "docs");
        assert!(!care.iter().any(|f| f.word == "foster"));
    }
}

pub fn nominalization_pattern() -> String {
    let keys: Vec<&str> = NOMINALIZATIONS.iter().map(|(key, _)| *key).collect();
    format!(
        r"(?-u:\b)(?:make|makes|made|making|take|takes|took|taking|give|gives|gave|giving|perform|performs|performed|performing|conduct|conducts|conducted|conducting|carry out|carries out|carried out|carrying out|undertake|undertakes|undertook|provide|provides|provided|providing|offer|offers|offered|offering|reach|reaches|reached|reaching|come to|comes to|came to|have|has|had|having)\s+(?:a|an|the)\s+(?:(?-u:\w)+\s+)?({})(?-u:\b)",
        keys.join("|")
    )
}
