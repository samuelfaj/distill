// Modified for Distill by Samuel Fajreldines, 2026.
//! The claim ledger and the sentence report (upstream `lib/claims.mjs`).

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

use super::align::{Alignment, BeforeStatus, align_sentences};
use super::markdown::{code_span_texts, code_spans, parse_document};
use super::model::Finding;
use super::profiles::PROSE_EXTENSIONS;

#[derive(Clone, Debug)]
pub(crate) struct Sentence {
    pub text: String,
    pub shown: String,
    pub line: usize,
    pub stock: bool,
}

fn regex(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).unwrap())
}

fn insensitive(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| {
        RegexBuilder::new(source)
            .case_insensitive(true)
            .build()
            .unwrap()
    })
}

fn prose_file(file: Option<&str>) -> bool {
    file.is_some_and(|file| {
        let lower = file.to_lowercase();
        PROSE_EXTENSIONS
            .iter()
            .any(|extension| lower.ends_with(extension))
    })
}

/// Every prose sentence with the line it starts on.
pub(crate) fn prose_sentences(source: &str, file: Option<&str>) -> Vec<Sentence> {
    static CODE_MARK: OnceLock<Regex> = OnceLock::new();
    static URL_MARK: OnceLock<Regex> = OnceLock::new();
    static MARK: OnceLock<Regex> = OnceLock::new();
    static URL_TOKEN: OnceLock<Regex> = OnceLock::new();
    static LIST_MARKER: OnceLock<Regex> = OnceLock::new();
    static LETTER: OnceLock<Regex> = OnceLock::new();
    let code_mark = regex(&CODE_MARK, r"(?-u:\b)CODE(?-u:\b)");
    let url_mark = regex(&URL_MARK, r"(?-u:\b)URL(?-u:\b)");
    let mark = regex(&MARK, r"(?-u:\b)CODE(?-u:\b)|(?-u:\b)URL(?-u:\b)");
    let url_token = regex(
        &URL_TOKEN,
        r"<(?:https?|mailto):[^<>]+>|https?://[^\s)\]>]+|(?-u:\b)URL(?-u:\b)",
    );
    let list_marker = regex(&LIST_MARKER, r"^(?-u:\d){1,3}[.)]$");
    let letter = regex(&LETTER, r"\p{L}");
    let line_paragraphs = !prose_file(file) && super::markdown::lines_are_paragraphs(source);
    let blocks = parse_document(source, line_paragraphs);
    let mut sentences = Vec::new();
    for block in blocks.iter().filter(|block| block.is_prose()) {
        let spans = code_span_texts(&block.raw);
        let replaced = {
            let ranges = code_spans(&block.raw);
            let mut out = String::new();
            let mut cursor = 0usize;
            for (start, end) in ranges {
                out.push_str(&block.raw[cursor..start]);
                out.push_str("CODE");
                cursor = end;
            }
            out.push_str(&block.raw[cursor..]);
            out
        };
        let unwrapped = super::markdown::unwrap_links(&replaced);
        let tokens: Vec<String> = url_token
            .find_iter(&unwrapped)
            .map(|m| m.as_str().to_owned())
            .collect();
        let code_lines = spans.len() == code_mark.find_iter(&block.text).count();
        let url_lines = tokens.len() == url_mark.find_iter(&block.text).count();
        let mut used_code = 0usize;
        let mut used_urls = 0usize;
        let mut restore = |text: &str| {
            let mut out = String::new();
            let mut cursor = 0usize;
            for m in mark.find_iter(text) {
                out.push_str(&text[cursor..m.start()]);
                let replacement = if m.as_str() == "CODE" {
                    if code_lines {
                        let value = spans.get(used_code).cloned();
                        used_code += 1;
                        value.unwrap_or_else(|| m.as_str().to_owned())
                    } else {
                        m.as_str().to_owned()
                    }
                } else if url_lines {
                    let value = tokens.get(used_urls).cloned();
                    used_urls += 1;
                    value
                        .map(|token| {
                            token
                                .trim_start_matches('<')
                                .trim_end_matches('>')
                                .to_owned()
                        })
                        .unwrap_or_else(|| m.as_str().to_owned())
                } else {
                    m.as_str().to_owned()
                };
                out.push_str(&replacement);
                cursor = m.end();
            }
            out.push_str(&text[cursor..]);
            out
        };
        for span in &block.spans {
            let text = span.text.clone();
            let shown = restore(&text);
            if list_marker.is_match(&text) || !letter.is_match(&text) {
                continue;
            }
            sentences.push(Sentence {
                text,
                shown,
                line: block.locate(span.start),
                stock: false,
            });
        }
    }
    sentences
}

const INSTRUCTION_VERBS: &[&str] = &[
    "add",
    "allow",
    "apply",
    "approve",
    "avoid",
    "back up",
    "call",
    "change",
    "check",
    "choose",
    "close",
    "confirm",
    "configure",
    "copy",
    "create",
    "delete",
    "disable",
    "enable",
    "ensure",
    "exclude",
    "include",
    "install",
    "keep",
    "limit",
    "lock",
    "log",
    "make sure",
    "move",
    "notify",
    "open",
    "pass",
    "place",
    "put",
    "remove",
    "rename",
    "replace",
    "report",
    "restart",
    "restrict",
    "review",
    "rotate",
    "run",
    "select",
    "send",
    "set",
    "stop",
    "store",
    "submit",
    "test",
    "update",
    "use",
    "verify",
    "wait",
    "write",
];

fn instruction_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        RegexBuilder::new(&format!(
            r"^(?:(?:please|then|also|first|next|finally)[, ]+)?(?:{})(?-u:\b)",
            INSTRUCTION_VERBS.join("|")
        ))
        .case_insensitive(true)
        .build()
        .unwrap()
    })
}

pub(crate) fn claim_tags(sentence: &str) -> Vec<&'static str> {
    static NUMBER: OnceLock<Regex> = OnceLock::new();
    static CAUSE: OnceLock<Regex> = OnceLock::new();
    static CONDITION: OnceLock<Regex> = OnceLock::new();
    static OBLIGATION: OnceLock<Regex> = OnceLock::new();
    static COMPARISON: OnceLock<Regex> = OnceLock::new();
    static NAME: OnceLock<Regex> = OnceLock::new();
    let mut tags = Vec::new();
    if regex(&NUMBER, r"(?-u:\d)").is_match(sentence) {
        tags.push("number");
    }
    if insensitive(
        &CAUSE,
        r"(?-u:\b)(?:because|since|so that|therefore|thus|hence|due to|as a result|leads? to|results? in|caused? by|which means|that means)(?-u:\b)",
    )
    .is_match(sentence)
    {
        tags.push("cause");
    }
    if insensitive(
        &CONDITION,
        r"(?-u:\b)(?:if|unless|provided that|as long as|whenever|until|only when|only after|only if)(?-u:\b)",
    )
    .is_match(sentence)
    {
        tags.push("condition");
    }
    let obligation = insensitive(
        &OBLIGATION,
        r"(?-u:\b)(?:must|required?|requires?|should|needs? to|have to|has to|never|always|do not|don['’]t|cannot|forbidden|mandatory)(?-u:\b)",
    );
    if obligation.is_match(sentence) || is_instruction(sentence) {
        tags.push("obligation");
    }
    if insensitive(
        &COMPARISON,
        r"(?-u:\b)(?:more|less|fewer|faster|slower|better|worse|smaller|larger|bigger|cheaper|lighter|higher|lower|than|compared (?:to|with)|unlike|best|worst|fastest|slowest|lightest|smallest|largest|cheapest)(?-u:\b)",
    )
    .is_match(sentence)
    {
        tags.push("comparison");
    }
    if regex(&NAME, r"[a-z,;:)] (\p{Lu}[\p{L}\p{N}]+)").is_match(sentence) {
        tags.push("name");
    }
    tags
}

pub(crate) fn commits_to(tags: &[&str]) -> bool {
    tags.iter()
        .any(|tag| matches!(*tag, "cause" | "condition" | "obligation" | "comparison"))
}

const SHAPE_RULES: &[&str] = &[
    "staccato",
    "triad",
    "repeated-openings",
    "dashes",
    "uniform-rhythm",
    "punctuation-monotony",
    "list-overuse",
    "exclamation-density",
    "heading-case",
    "heading-generic",
    "heading-echo",
    "bold-decoration",
    "emoji-decoration",
];

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn stock_sentences(sentences: &[Sentence], findings: &[Finding]) -> HashSet<String> {
    let quotes: Vec<String> = findings
        .iter()
        .filter(|finding| finding.kind == "slop" && !SHAPE_RULES.contains(&finding.rule.as_str()))
        .map(|finding| normalize(&finding.quote))
        .collect();
    sentences
        .iter()
        .map(|sentence| normalize(&sentence.text))
        .filter(|text| {
            quotes.iter().any(|quote| {
                if let Some(stem) = quote.strip_suffix('…') {
                    text.starts_with(stem)
                } else {
                    quote == text
                }
            })
        })
        .collect()
}

pub(crate) struct CutClaim {
    pub index: usize,
    pub tags: Vec<&'static str>,
    pub nearby: Vec<usize>,
}

#[allow(dead_code)]
pub(crate) struct ReplacedClaim {
    pub index: usize,
    pub now: usize,
}

pub(crate) struct SentenceReport {
    pub before: Vec<Sentence>,
    pub after: Vec<Sentence>,
    pub alignment: Alignment,
    pub cut: Vec<CutClaim>,
    #[allow(dead_code)]
    pub replaced: Vec<ReplacedClaim>,
    pub added: Vec<usize>,
    pub extra: Vec<usize>,
}

pub(crate) fn claimed_after(
    before: &[Sentence],
    after: &[Sentence],
    alignment: &Alignment,
) -> HashSet<usize> {
    let original: HashSet<String> = before.iter().map(|s| normalize(&s.text)).collect();
    let mut claimed: HashSet<usize> = alignment
        .before
        .iter()
        .flat_map(|entry| entry.to.clone())
        .collect();
    for (j, sentence) in after.iter().enumerate() {
        if original.contains(&normalize(&sentence.text)) {
            claimed.insert(j);
        }
    }
    claimed
}

pub(crate) fn nearby_after(
    alignment: &Alignment,
    i: usize,
    after_length: usize,
    claimed: &HashSet<usize>,
) -> Vec<usize> {
    let mut low: i64 = -1;
    for k in (0..i).rev() {
        if !alignment.before[k].to.is_empty() {
            low = *alignment.before[k].to.iter().max().unwrap() as i64;
            break;
        }
    }
    let mut high: i64 = after_length as i64;
    for k in (i + 1)..alignment.before.len() {
        if !alignment.before[k].to.is_empty() {
            high = *alignment.before[k].to.iter().min().unwrap() as i64;
            break;
        }
    }
    ((low + 1)..high)
        .filter(|j| !claimed.contains(&(*j as usize)))
        .map(|j| j as usize)
        .collect()
}

pub(crate) fn compare_sentences(
    before_source: &str,
    after_source: &str,
    file: Option<&str>,
    findings: Option<&[Finding]>,
) -> SentenceReport {
    let mut before = prose_sentences(before_source, file);
    let mut after = prose_sentences(after_source, file);
    let stock = findings.map(|findings| stock_sentences(&before, findings));
    if let Some(stock) = &stock {
        for sentence in &mut before {
            sentence.stock = stock.contains(&normalize(&sentence.text));
        }
    }
    let before_texts: Vec<&str> = before
        .iter()
        .map(|sentence| sentence.text.as_str())
        .collect();
    let after_texts: Vec<&str> = after
        .iter()
        .map(|sentence| sentence.text.as_str())
        .collect();
    let alignment = align_sentences(&before_texts, &after_texts);
    let claimed = claimed_after(&before, &after, &alignment);
    let mut cut = Vec::new();
    let mut replaced = Vec::new();
    let mut nearby_shown: HashSet<usize> = HashSet::new();
    for (i, entry) in alignment.before.iter().enumerate() {
        match entry.status {
            BeforeStatus::Cut => {
                let nearby = nearby_after(&alignment, i, after.len(), &claimed);
                for j in &nearby {
                    nearby_shown.insert(*j);
                }
                cut.push(CutClaim {
                    index: i,
                    tags: claim_tags(&before[i].text),
                    nearby,
                });
            }
            BeforeStatus::Replaced => replaced.push(ReplacedClaim {
                index: i,
                now: entry.to[0],
            }),
            _ => {}
        }
    }
    let added: Vec<usize> = alignment
        .after
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.status == super::align::AfterStatus::Added)
        .map(|(j, _)| j)
        .collect();
    let extra: Vec<usize> = (0..after.len())
        .filter(|j| {
            !claimed.contains(j)
                && alignment.after[*j].status != super::align::AfterStatus::Added
                && !nearby_shown.contains(j)
        })
        .collect();
    before.shrink_to_fit();
    after.shrink_to_fit();
    SentenceReport {
        before,
        after,
        alignment,
        cut,
        replaced,
        added,
        extra,
    }
}

fn is_instruction(sentence: &str) -> bool {
    instruction_regex().find(sentence).is_some_and(|hit| {
        let mut rest = sentence[hit.end()..].chars();
        let possessive = matches!(rest.next(), Some('\'' | '’'))
            && rest.next().is_some_and(|c| c.eq_ignore_ascii_case(&'s'));
        !possessive
    })
}

#[cfg(test)]
mod tests {
    use super::{claim_tags, is_instruction, prose_sentences};

    #[test]
    fn possessive_instruction_check_ignores_case() {
        assert!(!is_instruction("USE'S value"));
        assert!(!is_instruction("SET’S value"));
        assert!(is_instruction("Use it."));
    }

    #[test]
    fn a_sentence_after_an_empty_cleaned_line_keeps_the_paragraph_line() {
        let sentences = prose_sentences(
            "<resources>\n<string name=\"a\">Hello there.</string>\n</resources>",
            None,
        );
        assert_eq!(sentences.len(), 1);
        assert_eq!(sentences[0].line, 1);
    }

    #[test]
    fn a_possessive_verb_is_not_an_instruction() {
        assert!(claim_tags("Update the list.").contains(&"obligation"));
        assert!(!claim_tags("Update's the only option.").contains(&"obligation"));
    }
}
