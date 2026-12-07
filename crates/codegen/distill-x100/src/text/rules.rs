// Modified for Distill by Samuel Fajreldines, 2026.
//! Every rule, its weight and its detection (upstream `lib/rules/*.mjs`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

use super::model::{Block, BlockType, Hit};
use super::profiles::{ProfileConfig, SentenceLimits};
use super::text::{count_words, mean, stdev, to_fixed1};
use super::vocab::{self, find_vocab};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Blocks {
    Prose,
    Heading,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Block,
    Doc,
}

pub struct Rule {
    pub id: &'static str,
    pub kind: &'static str,
    pub group: &'static str,
    #[allow(dead_code)]
    pub title: &'static str,
    pub fix: &'static str,
    pub weight: f64,
    pub applies: &'static [&'static str],
    pub also_strict: &'static [&'static str],
    pub blocks: Blocks,
    pub scope: Scope,
    pub strict: bool,
    pub light: bool,
}

const EVERYWHERE: &[&str] = &["*"];
const PROSE: &[&str] = &["docs", "article", "message", "marketing"];
const NOT_NARRATIVE: &[&str] = &["ui", "docs", "article", "message", "marketing"];
const PLAIN_APPLIES: &[&str] = &["ui", "docs", "message", "article", "marketing"];

macro_rules! rule {
    ($id:literal, $kind:literal, $group:literal, $title:literal, $fix:literal, $weight:expr, $applies:expr) => {
        Rule {
            id: $id,
            kind: $kind,
            group: $group,
            title: $title,
            fix: $fix,
            weight: $weight,
            applies: $applies,
            also_strict: &[],
            blocks: Blocks::Prose,
            scope: Scope::Block,
            strict: false,
            light: false,
        }
    };
}

#[rustfmt::skip]
pub static RULES: &[Rule] = &[
    rule!("negative-parallelism", "slop", "staging", "Not X but Y", "State the point. Keep a contrast only when the reader really holds the opposite belief.", 2.0, EVERYWHERE),
    rule!("one-line-closer", "slop", "staging", "One-line closer or slogan fragment", "Cut a closer that repeats the paragraph. Merge fragments into one claim.", 1.5, NOT_NARRATIVE),
    rule!("staccato", "slop", "rhythm", "Run of tiny sentences", "Merge the fragments into one or two sentences that make a claim.", 1.5, &["docs", "article", "message", "marketing"]),
    rule!("profound-saying", "slop", "staging", "Saying that sounds deep", "Replace it with the specific claim, or cut it.", 1.5, EVERYWHERE),
    rule!("staged-runup", "slop", "staging", "Staged run-up before the point", "Delete the run-up and start with the point.", 2.0, EVERYWHERE),
    rule!("arguing-with-no-one", "slop", "staging", "Defending against an objection nobody made", "Remove the defence unless someone in the context raised the objection.", 0.75, PROSE),
    rule!("triad", "slop", "rhythm", "Forced triad", "Keep three items only when the meaning has three parts. Otherwise say the one thing that is true.", 0.75, PROSE),
    rule!("repeated-openings", "slop", "rhythm", "Same opening word three times in a row", "Merge two of the sentences, or start one with the action or the condition.", 0.75, &["docs", "article", "message"]),
    rule!("dashes", "slop", "rhythm", "Dash used as a clause separator", "Use a period, colon, comma or parentheses. Vary them. Do not swap every dash for a comma.", 1.0, &["ui", "docs", "article", "message", "marketing"]),
    rule!("stacked-hedges", "slop", "rhythm", "Stacked hedges", "Keep one hedge, and only if the source supports it.", 1.0, NOT_NARRATIVE),
    rule!("chatbot-residue", "slop", "residue", "Chatbot residue", "Delete the wrapper. Keep the content.", 3.0, NOT_NARRATIVE),
    rule!("knowledge-limit", "slop", "residue", "Guess about missing sources or knowledge limits", "Say what the source does not show, or cut the sentence. Never guess to fill the gap.", 2.5, NOT_NARRATIVE),
    rule!("corrective-framing", "slop", "residue", "Corrective framing of a source or claim", "State what the evidence shows. Drop the instruction about how to read it.", 2.0, NOT_NARRATIVE),
    rule!("template-leftover", "slop", "residue", "Template placeholder left in the text", "Fill in the real value or remove the sentence.", 3.0, &["article", "message", "marketing"]),
    rule!("meta-text", "slop", "residue", "Text about the document instead of the subject", "Write about the subject. Let headings and layout do the signposting.", 1.0, &["docs", "article", "message"]),
    rule!("ending-summary", "slop", "staging", "Summary closer", "End on the last concrete fact, or on the action the reader should take.", 1.5, &["docs", "article", "message"]),
    Rule { scope: Scope::Doc, ..rule!("uniform-rhythm", "slop", "rhythm", "Sentence lengths barely vary", "Mix lengths: fold two linked ideas into one longer sentence, and let one short sentence stand where it matters.", 2.0, &["docs", "article", "message", "marketing"]) },
    Rule { blocks: Blocks::All, ..rule!("emoji-decoration", "slop", "format", "Emoji as decoration", "Remove the emoji. Keep one only where a person would really send it.", 1.0, &["ui", "docs", "article", "message"]) },
    rule!("stock-vocabulary", "slop", "inflation", "Words that cluster in padded, generic text", "Use the plain word, or say the concrete thing. One stray word is fine; a cluster is the tell.", 2.0, EVERYWHERE),
    rule!("inflated-significance", "slop", "inflation", "Inflated significance", "Keep the fact. Cut the claim about what it means.", 2.0, &["docs", "article", "message", "marketing"]),
    rule!("vague-association", "slop", "inflation", "Vague connection between topics", "Name the actual relation the source gives. If it gives none, cut the sentence.", 1.5, NOT_NARRATIVE),
    rule!("ing-rider", "slop", "inflation", "Trailing -ing clause that adds a claim", "Cut the rider unless the source states the claim. If it does, make it its own sentence.", 2.0, PROSE),
    rule!("sales-language", "slop", "inflation", "Sales language", "Say what the thing is and does. Use a number or a fact in place of the adjective.", 1.5, &["ui", "docs", "article", "message", "marketing"]),
    rule!("borrowed-authority", "slop", "inflation", "Unnamed authority", "Name who said what, with a source, or cut it. Never invent a source.", 1.5, PROSE),
    rule!("avoid-copula", "slop", "inflation", "Avoiding \"is\", \"are\" and \"has\"", "Use is, are or has.", 1.5, PROSE),
    Rule { scope: Scope::Doc, ..rule!("bold-decoration", "slop", "format", "Bold used as decoration", "Remove the bold. Turn the list into prose if the labels add nothing. Keep bold for warnings and UI names.", 1.0, PROSE) },
    Rule { blocks: Blocks::Heading, ..rule!("heading-case", "slop", "format", "Title Case heading", "Use sentence case unless the house style says otherwise.", 0.25, &["docs", "article"]) },
    Rule { blocks: Blocks::Heading, ..rule!("heading-generic", "slop", "format", "Generic summary heading", "Name what the section holds, or drop the section.", 0.75, &["article", "message"]) },
    Rule { scope: Scope::Doc, ..rule!("heading-echo", "slop", "format", "First line repeats the heading", "Delete the line and start with the first fact.", 1.0, &["docs", "article"]) },
    Rule { scope: Scope::Doc, ..rule!("punctuation-monotony", "slop", "rhythm", "Almost no punctuation beyond commas and periods", "Where a colon, a question, parentheses or a quote would be natural, use it.", 1.0, &["article", "message", "marketing"]) },
    Rule { scope: Scope::Doc, ..rule!("list-overuse", "slop", "format", "Prose broken into bullets", "Write connected prose when the points depend on each other.", 1.0, &["article", "message"]) },
    Rule { scope: Scope::Doc, ..rule!("contrast-closer", "slop", "rhythm", "Paragraphs end on a short punchline", "End the paragraph on its last real point. Keep a short closing sentence only where it earns its place.", 1.5, &["docs", "article", "message", "marketing"]) },
    Rule { scope: Scope::Doc, ..rule!("exclamation-density", "slop", "rhythm", "Too many exclamation marks", "Keep an exclamation mark for the rare sentence that is truly excited.", 1.0, &["ui", "docs", "article", "message"]) },
    Rule { scope: Scope::Doc, ..rule!("courtesy-padding", "slop", "boilerplate", "Stock courtesy and service boilerplate", "Keep one thank-you and one specific apology at most. Say what happened and what you did. Cut the reassurance and the closer.", 1.5, &["docs", "article", "message", "marketing"]) },
    Rule { scope: Scope::Doc, ..rule!("self-promotion", "slop", "boilerplate", "Stock self-description", "Say what you did, with the number and the name. Cut the trait.", 1.5, &["docs", "article", "message", "marketing"]) },
    rule!("ui-fluff", "slop", "ui", "Marketing fluff in an interface string", "Say what the control does or what happened. \"Play\", \"Saved.\", \"No photos yet.\"", 1.0, &["ui", "marketing"]),
    rule!("fiction-cliche", "slop", "fiction", "Stock fantasy and fiction phrase", "Replace it with a detail only this story has: a name, an object, a sound.", 1.0, &["narrative"]),
    Rule { scope: Scope::Doc, ..rule!("fiction-stock-name", "slop", "fiction", "Stock fantasy name", "Keep the author's names. Report the name and offer a rename; never rename silently.", 0.25, &["narrative"]) },
    Rule { light: true, ..rule!("long-sentence", "clarity", "structure", "Long sentence", "Split at the second idea. Put the condition first, then the action.", 1.0, EVERYWHERE) },
    Rule { also_strict: &["article", "marketing"], ..rule!("semicolon", "clarity", "structure", "Semicolon", "Use two sentences, or join with \"and\" or \"because\".", 0.5, &["ui", "docs", "message"]) },
    rule!("wordy-phrase", "clarity", "words", "Wordy phrase", "Use the short form.", 0.5, PLAIN_APPLIES),
    rule!("plain-word", "clarity", "words", "Heavy word with a plain equivalent", "Use the plain word.", 0.5, PLAIN_APPLIES),
    rule!("nominalization", "clarity", "words", "Action buried in a noun", "Put the action in the verb: \"decide\", not \"make a decision\".", 0.5, &["ui", "docs", "message", "article"]),
    rule!("passive-voice", "clarity", "structure", "Passive voice", "Name the actor and use an active verb, unless the actor is unknown or unimportant.", 0.5, &["ui", "docs", "message", "article", "marketing"]),
    rule!("idiom", "clarity", "words", "Idiom or business cliche", "Say the literal thing.", 0.75, &["ui", "docs", "article", "marketing"]),
    Rule { strict: true, ..rule!("modal-strict", "clarity", "words", "Modal other than can, must or will", "Use can, must or will. Keep the source certainty: \"might fail\" becomes \"can fail\", never \"fails\".", 0.25, &["ui", "docs", "message", "article", "marketing"]) },
    rule!("paragraph-length", "clarity", "structure", "Paragraph too long", "Split by topic. Put the topic sentence first.", 1.0, &["docs", "article", "message", "marketing"]),
    rule!("ui-vague-error", "slop", "ui", "Vague error or apology", "Say what happened and what the reader can do: \"Could not save. The disk is full.\"", 1.5, &["ui"]),
    rule!("click-here", "clarity", "words", "Link text that says nothing", "Make the link text name the destination.", 0.5, &["ui", "docs"]),
];

pub fn rule_by_id(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|rule| rule.id == id)
}

pub struct RuleCtx<'a> {
    pub blocks: &'a [Block],
    pub profile: &'a str,
    pub limits: &'a SentenceLimits,
    pub config: &'a ProfileConfig,
    pub block: Option<&'a Block>,
}

fn words_in(text: &str) -> usize {
    count_words(text)
}

pub fn applies_at(rule: &Rule, profile: &str, level: &str) -> bool {
    if rule.strict && level != "strict" {
        return false;
    }
    if rule.kind == "clarity" && level == "light" && !rule.light {
        return false;
    }
    if rule.applies.contains(&"*") || rule.applies.contains(&profile) {
        return true;
    }
    level == "strict" && rule.also_strict.contains(&profile)
}

pub fn block_matches(rule: &Rule, block: &Block) -> bool {
    match rule.blocks {
        Blocks::Heading => block.kind == BlockType::Heading,
        Blocks::All => true,
        Blocks::Prose => block.is_prose(),
    }
}

pub fn detect(rule: &Rule, ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let block = ctx.block;
    match rule.id {
        "negative-parallelism" => negative_parallelism(ctx),
        "one-line-closer" => one_line_closer(block.unwrap()),
        "staccato" => staccato(block.unwrap()),
        "profound-saying" => regex_hits(&data().sayings, &block.unwrap().text),
        "staged-runup" => staged_runup(block.unwrap()),
        "arguing-with-no-one" => regex_hits(&data().defences, &block.unwrap().text),
        "triad" => triad(block.unwrap()),
        "repeated-openings" => repeated_openings(block.unwrap()),
        "dashes" => dash_hits(block.unwrap()),
        "stacked-hedges" => regex_hits(&data().hedges, &block.unwrap().text),
        "chatbot-residue" => chatbot_residue(block.unwrap()),
        "knowledge-limit" => regex_hits(&data().knowledge_limits, &block.unwrap().text),
        "corrective-framing" => weighted_hits(&data().corrective, &block.unwrap().text),
        "template-leftover" => regex_hits(&data().templates, &block.unwrap().text),
        "meta-text" => regex_hits(&data().meta, &block.unwrap().text),
        "ending-summary" => sentence_hits(&data().endings, block.unwrap()),
        "uniform-rhythm" => uniform_rhythm(ctx),
        "emoji-decoration" => emoji_decoration(block.unwrap()),
        "stock-vocabulary" => stock_vocabulary(ctx),
        "inflated-significance" => weighted_hits(&data().significance, &block.unwrap().text),
        "vague-association" => regex_hits(&data().association, &block.unwrap().text),
        "ing-rider" => weighted_hits(&data().riders, &block.unwrap().text),
        "sales-language" => regex_hits(&data().sales, &block.unwrap().text),
        "borrowed-authority" => borrowed_authority(block.unwrap()),
        "avoid-copula" => weighted_hits(&data().copula, &block.unwrap().text),
        "bold-decoration" => bold_decoration(ctx),
        "heading-case" => heading_case(block.unwrap()),
        "heading-generic" => heading_generic(block.unwrap()),
        "heading-echo" => heading_echo(ctx),
        "punctuation-monotony" => punctuation_monotony(ctx),
        "list-overuse" => list_overuse(ctx),
        "contrast-closer" => contrast_closer(ctx),
        "exclamation-density" => exclamation_density(ctx),
        "courtesy-padding" => clustered_hits(&data().courtesy, ctx.blocks),
        "self-promotion" => clustered_hits(&data().self_promotion, ctx.blocks),
        "ui-fluff" => weighted_hits(&data().ui_fluff, &block.unwrap().text),
        "fiction-cliche" => weighted_hits(&data().fiction_cliches, &block.unwrap().text),
        "fiction-stock-name" => fiction_stock_name(ctx),
        "long-sentence" => long_sentence(ctx),
        "semicolon" => regex_hits(&data().semicolon, &block.unwrap().text),
        "wordy-phrase" => wordy_phrase(block.unwrap()),
        "plain-word" => plain_word(block.unwrap()),
        "nominalization" => nominalization(block.unwrap()),
        "passive-voice" => passive_voice(block.unwrap()),
        "idiom" => regex_hits(&data().idioms, &block.unwrap().text),
        "modal-strict" => regex_hits(&data().modal, &block.unwrap().text),
        "paragraph-length" => paragraph_length(ctx),
        "ui-vague-error" => regex_hits(&data().vague_errors, &block.unwrap().text),
        "click-here" => regex_hits(&data().click_here, &block.unwrap().text),
        _ => Vec::new(),
    }
}

// ---- shared hit helpers ----

pub fn drop_overlaps(mut hits: Vec<Hit>) -> Vec<Hit> {
    hits.sort_by(|a, b| a.index.cmp(&b.index).then(b.length.cmp(&a.length)));
    let mut kept = Vec::new();
    let mut end = 0usize;
    let mut started = false;
    for hit in hits {
        if started && hit.index < end {
            continue;
        }
        started = true;
        end = hit.index + hit.length;
        kept.push(hit);
    }
    kept
}

fn regex_hits(patterns: &[Regex], text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    for pattern in patterns {
        for m in pattern.find_iter(text) {
            hits.push(Hit::new(m.start(), m.len(), m.as_str()));
        }
    }
    drop_overlaps(hits)
}

fn weighted_hits(entries: &[(Regex, f64)], text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (pattern, weight) in entries {
        for m in pattern.find_iter(text) {
            hits.push(Hit::weighted(m.start(), m.len(), m.as_str(), *weight));
        }
    }
    drop_overlaps(hits)
}

fn sentence_hits(patterns: &[Regex], block: &Block) -> Vec<Hit> {
    let mut hits = Vec::new();
    for span in &block.spans {
        for pattern in patterns {
            for m in pattern.find_iter(&span.text) {
                hits.push(Hit::new(span.start + m.start(), m.len(), m.as_str()));
            }
        }
    }
    drop_overlaps(hits)
}

fn runs_of(
    spans: &[super::model::Span],
    predicate: impl Fn(&super::model::Span) -> bool,
    min_length: usize,
) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=spans.len() {
        let ok = i < spans.len() && predicate(&spans[i]);
        if ok && start.is_none() {
            start = Some(i);
        }
        if !ok {
            if let Some(first) = start
                && i - first >= min_length
            {
                runs.push((first, i));
            }
            start = None;
        }
    }
    runs
}

fn prose_sentence_counts(blocks: &[Block]) -> Vec<usize> {
    let mut counts = Vec::new();
    for block in blocks {
        if block.kind == BlockType::Paragraph || block.kind == BlockType::Quote {
            for span in &block.spans {
                counts.push(words_in(&span.text));
            }
        }
    }
    counts
}

fn clip(text: &str) -> String {
    const LIMIT: usize = 170;
    const KEEP: usize = 167;
    let mut units = 0usize;
    let mut prefix_units = 0usize;
    let mut prefix_end = text.len();
    let mut taking = true;
    for (index, c) in text.char_indices() {
        if taking {
            if prefix_units + c.len_utf16() > KEEP {
                prefix_end = index;
                taking = false;
            } else {
                prefix_units += c.len_utf16();
            }
        }
        units += c.len_utf16();
        if units > LIMIT {
            return format!("{}…", &text[..prefix_end]);
        }
    }
    text.to_owned()
}

pub fn quote_for(block: &Block, hit: &Hit) -> (String, String) {
    let span = block
        .spans
        .iter()
        .find(|s| hit.index >= s.start && hit.index < s.end)
        .or_else(|| block.spans.first());
    let text = span.map_or(block.text.as_str(), |s| s.text.as_str());
    let start = span.map_or(0, |s| s.start);
    let quote = clip(text);
    let shown = clip(with_code(block, start, text).as_ref());
    (quote, shown)
}

fn with_code<'a>(block: &Block, start: usize, text: &'a str) -> std::borrow::Cow<'a, str> {
    if block.raw.is_empty() || !block.has_code {
        return std::borrow::Cow::Borrowed(text);
    }
    let spans = super::markdown::code_span_texts(&block.raw);
    let marks = block.text.matches("CODE").count();
    if spans.len() != marks {
        return std::borrow::Cow::Borrowed(text);
    }
    let before = block.text[..start.min(block.text.len())]
        .matches("CODE")
        .count();
    let mut used = before;
    let mut out = String::new();
    let mut rest = text;
    while let Some(index) = rest.find("CODE") {
        out.push_str(&rest[..index]);
        out.push_str(spans.get(used).map_or("CODE", String::as_str));
        used += 1;
        rest = &rest[index + 4..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn is_instruction(sentence: &str) -> bool {
    static FIRST: OnceLock<Regex> = OnceLock::new();
    static VERBS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    let re = FIRST.get_or_init(|| Regex::new(r"^\W*([A-Za-z]+)").unwrap());
    let verbs = VERBS.get_or_init(|| IMPERATIVE_VERBS.split(' ').collect());
    let Some(caps) = re.captures(sentence) else {
        return false;
    };
    verbs.contains(caps.get(1).unwrap().as_str().to_lowercase().as_str())
}

const IMPERATIVE_VERBS: &str = "add apply ask attach avoid back be bring build call cancel change check choose clear click close configure confirm connect copy create define delete deploy disable do download drag drop edit enable enter ensure export fill find follow generate get give go hold import include insert install keep launch leave let load log make mark move name navigate note open pass paste pick place press prepare provide pull push put read refer register remove rename replace report restart restore return review run save scroll search see select send set show sign skip start stop submit swipe switch take tap test try turn type undo uninstall update upload use verify visit wait write";

fn has_citation(text: &str) -> bool {
    static CITATION: OnceLock<Regex> = OnceLock::new();
    let re = CITATION
        .get_or_init(|| Regex::new(r"\[\d+\]|\(\w+(?: et al\.)?,? \d{4}\)|\bURL\b").unwrap());
    re.is_match(text)
}

fn first_word(sentence: &str) -> Option<String> {
    static FIRST: OnceLock<Regex> = OnceLock::new();
    let re = FIRST.get_or_init(|| Regex::new(r"^\W*([A-Za-z']+)").unwrap());
    re.captures(sentence)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_lowercase())
}

// ---- regex data ----

struct Data {
    just_but: Regex,
    just_but_terminator: Regex,
    not_x_its_y: Regex,
    no_no_just: Regex,
    rather_than: Vec<(Regex, f64)>,
    prev_negates: Regex,
    next_reveals: Regex,
    closers: Vec<Regex>,
    every_single: Regex,
    sayings: Vec<Regex>,
    runups: Vec<(Regex, f64)>,
    runup_sentences: Vec<Regex>,
    defences: Vec<Regex>,
    triad: Regex,
    adjective_end: Regex,
    abstract_end: Regex,
    em_dash: Regex,
    spaced_dash: Regex,
    cjk: Regex,
    lone_dash: Regex,
    hedges: Vec<Regex>,
    residue: Vec<(Regex, f64)>,
    residue_exclude: Regex,
    residue_openers: Vec<Regex>,
    knowledge_limits: Vec<Regex>,
    corrective: Vec<(Regex, f64)>,
    templates: Vec<Regex>,
    meta: Vec<Regex>,
    endings: Vec<Regex>,
    significance: Vec<(Regex, f64)>,
    association: Vec<Regex>,
    riders: Vec<(Regex, f64)>,
    sales: Vec<Regex>,
    authority: Vec<Regex>,
    copula: Vec<(Regex, f64)>,
    generic_heading: Regex,
    ui_fluff: Vec<(Regex, f64)>,
    stock_names: Regex,
    fiction_cliches: Vec<(Regex, f64)>,
    semicolon: Vec<Regex>,
    wordy: Vec<(Regex, String)>,
    plain: Vec<(Regex, String)>,
    idioms: Vec<Regex>,
    nominalization: Regex,
    passive: Regex,
    modal: Vec<Regex>,
    vague_errors: Vec<Regex>,
    click_here: Vec<Regex>,
    courtesy: Vec<(Regex, f64)>,
    self_promotion: Vec<(Regex, f64)>,
}

fn ci(source: &str) -> Regex {
    RegexBuilder::new(source)
        .case_insensitive(true)
        .build()
        .unwrap_or_else(|error| panic!("regex {source}: {error}"))
}

fn cs(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("regex {source}: {error}"))
}

fn weighted_ci(items: &[(&str, f64)]) -> Vec<(Regex, f64)> {
    items
        .iter()
        .map(|(source, weight)| (ci(source), *weight))
        .collect()
}

fn data() -> &'static Data {
    static DATA: OnceLock<Data> = OnceLock::new();
    DATA.get_or_init(build_data)
}

fn build_data() -> Data {
    Data {
        just_but: ci(r"(?:\bnot|n['’]t) (?:just|only|merely|simply)\b"),
        just_but_terminator: ci(
            r"\bbut\b|\bit['’]s\b|\bit is\b|\bthey['’]re\b|\bthey are\b|\balso\b|[;—–]|\s-{1,2}\s",
        ),
        not_x_its_y: ci(
            r"\b(?:it|this|that|they|these|those)(?:['’]s|['’]re| is| are| was| were)?\s+(?:not|isn['’]t|aren['’]t|wasn['’]t|weren['’]t)\s+(?:a |an |the |about |just |only )?[^.!?;,—–]{1,60}[,;:—–]\s*(?:it['’]s|it is|this is|that['’]s|they['’]re|they are)\b",
        ),
        no_no_just: ci(r"\bno [a-z]+(?: [a-z]+)?, no [a-z]+(?: [a-z]+)?,? (?:just|only|simply)\b"),
        rather_than: weighted_ci(&[
            (r"^rather than\b", 0.75),
            (r"\b\w+ rather than (?:a|an|simply|just|merely)\b", 0.5),
        ]),
        prev_negates: ci(
            r"^(?:this|that|it|these|those|they)\s+(?:doesn['’]t mean|does not mean|(?:isn['’]t|is not|wasn['’]t|was not|aren['’]t|are not|weren['’]t|were not) (?:just|only|merely|simply|about|a|an|the))\b",
        ),
        next_reveals: ci(
            r"^(?:it|this|that|they)(?:['’]s|['’]re| is| are| means?| was)\b|^(?:instead|rather)\b",
        ),
        closers: vec![
            ci(
                r"^(?:and )?(?:that|this)(?:['’]s| is) (?:the )?(?:real|whole|entire|actual|true) (?:point|win|magic|beauty|power|difference|catch|secret|story|takeaway|lesson|kicker)\b",
            ),
            ci(
                r"^(?:and )?(?:that|this)(?:['’]s| is) (?:the )?(?:magic|beauty|power|win|kicker)\b[^.!?]{0,30}[.!]$",
            ),
            ci(r"^let that sink in\b"),
            ci(r"^read that again\b"),
            ci(r"^think about that\b"),
            ci(r"^(?:simple|easy) as that\b"),
            ci(r"^(?:full stop|period|end of story)[.!]?$"),
            ci(r"^that['’]s (?:it|all)[.!]?$"),
            ci(
                r"^no (?:fluff|hype|magic|nonsense|catch|gimmicks|surprises|exceptions|excuses|compromises|guesswork|guessing|setup|config|configuration|boilerplate|bloat)\b[^.!?]{0,20}[.!]$",
            ),
        ],
        every_single: ci(r"\b(?:every|each|one)\. (?:single|more|last)\. \w+"),
        sayings: vec![
            ci(r"\bat (?:its|the) (?:core|heart)\b"),
            ci(
                r"\bthe (?:real|true|actual) (?:question|challenge|problem|issue|magic|power|win|beauty|difference|secret) (?:is|isn['’]t|lies)\b",
            ),
            ci(
                r"\bin today['’]s (?:fast[- ]paced|digital|modern|ever[- ]changing|rapidly (?:evolving|changing)|interconnected|competitive)\b",
            ),
            ci(
                r"\bin (?:an|the) (?:ever[- ](?:evolving|changing|shifting)|increasingly \w+) (?:world|landscape|era|age|environment)\b",
            ),
            ci(r"\bin (?:a|an|the) (?:world|era|age|time|landscape) (?:where|of rapid)\b"),
            ci(r"\bthe (?:truth|reality) is\b"),
            ci(r"\bhere['’]s the (?:thing|catch|kicker|truth|deal)\b"),
            ci(r"\bthe (?:beauty|magic) of\b"),
        ],
        runups: weighted_ci(&[
            (
                r"\blet['’]s (?:dive|delve|unpack|break (?:it|this|that) down|jump (?:in|right in))\b",
                2.0,
            ),
            (r"\bdive right in\b", 2.0),
            (
                r"\bhere['’]s (?:what|everything|all) (?:you|we) (?:need|should|want) to know\b",
                2.0,
            ),
            (r"\bwithout further ado\b", 2.0),
            (r"\bbuckle up\b", 2.0),
            (
                r"\bwhether you['’]re (?:a|an) (?:beginner|newcomer|novice|seasoned|veteran|expert|developer|pro|professional|small|large|first-time|casual|hardcore)[^.!?]{0,60}\bor\b",
                2.0,
            ),
            (r"\bever wondered\b", 2.0),
            (
                r"\bit(?:['’]s| is) (?:(?:important|crucial|essential|vital) to (?:note|mention|remember|recognize|understand)|worth (?:noting|mentioning|remembering|pointing out|emphasi[sz]ing)) that\b",
                1.5,
            ),
            (r"\blet['’]s (?:explore|take a (?:closer )?look)\b", 0.5),
            (
                r"\bin this (?:article|post|guide|tutorial|blog|section|chapter|document|readme),? (?:we(?:['’]ll| will)|i(?:['’]ll| will)|you(?:['’]ll| will)) (?:explore|discuss|dive|delve|unpack|examine|look)\b",
                0.5,
            ),
        ]),
        runup_sentences: vec![
            ci(r"^(?:honestly|truthfully|frankly)\?"),
            ci(r"^imagine (?:a world|if|waking up|having|being|a future)\b"),
        ],
        defences: vec![
            ci(r"\bto be (?:clear|fair|honest|frank|precise)\b"),
            ci(r"\bmake no mistake\b"),
            ci(r"\blet me be (?:clear|direct|honest|blunt|frank)\b"),
            ci(r"\bi['’]m not saying\b"),
            ci(r"\bit['’]s (?:tempting|easy) to (?:think|assume|believe|say|dismiss|treat|see)\b"),
            ci(r"\byou might (?:think|assume|expect|wonder|ask)\b"),
            ci(r"\bsome (?:might|may|will) (?:argue|say|think|object)\b"),
            ci(r"\bcontrary to (?:popular|common) (?:belief|opinion|wisdom)\b"),
            ci(r"\bit['’]s a common (?:misconception|myth)\b"),
        ],
        triad: ci(r"\b([a-z][a-z-]{2,40}), ([a-z][a-z-]{2,40}),? (?:and|or) ([a-z][a-z-]{2,40})\b"),
        adjective_end: cs(r"(?:ive|ble|ful|ous|ic|ish|less|ary|ory|ent|ant)$"),
        abstract_end: cs(r"(?:ity|ness|ment|tion|sion|ance|ence|ship|ism)$"),
        em_dash: cs("—"),
        spaced_dash: cs(" - "),
        cjk: cs(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]"),
        lone_dash: cs(r"^[-–—]{1,2}$"),
        hedges: vec![
            ci(
                r"\b(?:could|might|may|can|would)\s+(?:potentially|possibly|perhaps|arguably|conceivably)\b",
            ),
            ci(r"\b(?:potentially|possibly|arguably|perhaps)\s+(?:could|might|may|can)\b"),
            ci(r"\b(?:generally|typically|usually|often|normally)\s+tends?\s+to\b"),
            ci(r"\btends?\s+to\s+(?:generally|typically|usually|often|normally)\b"),
            ci(
                r"\bit (?:may|might|could) be (?:possible|worth noting|argued|said|suggested) that\b",
            ),
            ci(
                r"\bit (?:is|can be) (?:possible|argued|said|suggested) that (?:it |this |they |there )?(?:may|might|could)\b",
            ),
        ],
        residue: weighted_ci(&[
            (
                r"\bas an? (?:ai|large language model|language model|llm)\b",
                3.0,
            ),
            (r"\bgreat (?:question|point|catch|idea)!", 3.0),
            (
                r"\b(?:excellent|fantastic|wonderful|fascinating|insightful) (?:question|point|observation)\b",
                3.0,
            ),
            (r"\bi hope (?:this|that) helps\b", 3.0),
            (
                r"\bi['’]d be happy to (?:help|assist|explain|clarify)\b",
                3.0,
            ),
            (r"\bi['’]m happy to help\b", 3.0),
            (r"\bsure[!,] (?:here|let me|i can)\b", 3.0),
            (
                r"\bhere(?:['’]s| is| are) (?:a|an|the) (?:breakdown|summary|overview|comprehensive|detailed|quick|concise|simplified|rewritten|revised|improved|updated)\b",
                3.0,
            ),
            (
                r"\bbelow is (?:a|an|the) (?:detailed |comprehensive |quick |concise )?(?:overview|summary|breakdown|list|guide|explanation|version)\b",
                3.0,
            ),
            (r"\bis there anything else\b", 3.0),
            (
                r"\bthank you for (?:your question|asking|reaching out|bringing)\b",
                3.0,
            ),
            (r"\byou['’]re absolutely right\b", 3.0),
            (r"\bsorry for the confusion\b", 3.0),
            (r"\bi apologi[sz]e for\b", 3.0),
            (
                r"\bfeel free to (?:reach out|ask|let me know|contact|share|adjust|modify|customi[sz]e)\b",
                1.0,
            ),
            (r"\blet me know if (?:you|there)\b", 1.0),
            (r"\b(?:do not|don['’]t) hesitate to\b", 1.0),
            (r"\bwould you like (?:me )?to\b", 1.0),
            (r"\bhappy to help\b", 1.0),
        ]),
        residue_exclude: ci(
            r"^ (?:any|the|this) (?:inconvenience|confusion|frustration|trouble|disruption)",
        ),
        residue_openers: vec![ci(r"^(?:certainly|absolutely|of course)[!.]")],
        knowledge_limits: vec![
            ci(
                r"\bas of my (?:last|latest|most recent) (?:knowledge |training )?(?:update|training|cutoff|knowledge)\b",
            ),
            ci(r"\bmy (?:knowledge|training) (?:cutoff|cut-off|data)\b"),
            ci(r"\bup to my last (?:training|knowledge)\b"),
            ci(r"\bi (?:don['’]t|do not) have (?:access to|specific information|real-time)\b"),
            ci(
                r"\b(?:specific )?(?:details|information|data) (?:about [^.!?]{1,60} )?(?:are|is|remain|remains) (?:limited|scarce|unclear|unavailable|sparse)\b",
            ),
            ci(
                r"\b(?:is|are) not (?:widely|publicly|extensively|well|readily) (?:documented|available|known|disclosed|reported)\b",
            ),
            ci(
                r"\bin the (?:provided|available|given|cited) (?:sources|search results|information|context|text|materials)\b",
            ),
            ci(
                r"\bbased on (?:the )?(?:available|provided|given|public) (?:information|sources|context|data|text)\b",
            ),
        ],
        corrective: weighted_ci(&[
            (
                r"\bshould (?:be )?(?:treated|viewed|seen|read|understood|regarded|interpreted|approached) as\b[^.!?]{0,100}?\brather than\b",
                3.0,
            ),
            (
                r"\b(?:does not|doesn['’]t|do not|don['’]t) (?:by itself|in itself|on its own|alone) (?:establish|prove|confirm|demonstrate)\b",
                2.0,
            ),
            (r"\bshould not be confused with\b", 1.0),
        ]),
        templates: vec![
            cs(r"\[(?:your|insert)\s[^\]]{0,40}\]"),
            cs(r"\blorem ipsum\b"),
            cs(r"<insert [^>]+>"),
            cs(r"\bINSERT_(?:NAME|HERE|DESCRIPTION)\b"),
        ],
        meta: vec![
            ci(
                r"\bthis (?:article|document|guide|section|post|page|readme|tutorial|chapter|report) (?:will|aims to|provides?|explores?|covers?|outlines?|discusses?|offers?|serves?|presents?|examines?)\b",
            ),
            ci(
                r"\bthe (?:table|list|following|section|chart|figure|diagram) (?:below|above) (?:shows?|compares?|lists?|outlines?|summari[sz]es?|provides?|illustrates?)\b",
            ),
            ci(r"\bas (?:mentioned|discussed|noted|stated) (?:earlier|above|previously|before)\b"),
            ci(
                r"\bthe following (?:section|sections|table|list|steps|paragraphs?) (?:outline|outlines|provides?|describes?|shows?|covers?|explains?)\b",
            ),
            ci(r"\bin (?:this|the following) (?:section|chapter),? (?:we|i|you)\b"),
        ],
        endings: vec![
            cs(
                r"^(?:in conclusion|in summary|to summari[sz]e|to sum up|in closing|all in all|the bottom line is|in essence)\b",
            ),
            cs(r"^(?:overall|ultimately|in short|in the end|at the end of the day),"),
        ],
        significance: weighted_ci(&[
            (
                r"\b(?:marks?|marked|marking)\s+(?:a|an|the)\s+(?:pivotal|significant|major|important|turning|defining|key|crucial|notable)\s+(?:moment|point|milestone|step|shift|chapter|era)\b",
                2.0,
            ),
            (
                r"\b(?:stands?|serves?|remains?) as an? (?:testament|beacon|reminder|symbol|catalyst|cornerstone)\b",
                2.0,
            ),
            (
                r"\bplays? an? (?:vital|crucial|pivotal|key|significant|major|central|essential|critical|integral) role\b",
                1.5,
            ),
            (
                r"\b(?:rich|vibrant|diverse) (?:tapestry|array|heritage|landscape) of\b",
                2.0,
            ),
            (
                r"\bleaves? an? (?:lasting|indelible|enduring|profound) (?:mark|impact|legacy|impression)\b",
                2.0,
            ),
            (r"\breflects? a broader\b", 2.0),
            (
                r"\b(?:highlights?|underscores?) the (?:importance|need|significance|value|role) of\b",
                2.0,
            ),
            (r"\bpav(?:es|ed|ing) the way (?:for|to)\b", 1.5),
            (r"\bshaping the future of\b", 2.0),
            (r"\bthe future (?:looks|is) (?:bright|promising)\b", 2.0),
            (r"\bcontinues? to (?:inspire|captivate|resonate)\b", 1.5),
            (r"\bsetting the stage for\b", 1.5),
            (r"\ba (?:watershed|defining) moment\b", 2.0),
            (r"\bhas become increasingly\b", 1.0),
            (
                r"\bgrowing (?:recognition|awareness|importance|demand) (?:of|for|that)\b",
                1.0,
            ),
            (r"\b(?:broader|wider) (?:implications|significance)\b", 1.0),
            (r"\bin the realm of\b", 1.0),
            (r"\bcontribut(?:e|es|ing) meaningfully to\b", 1.5),
            (r"\bthe advancement of\b", 0.75),
        ]),
        association: vec![
            ci(
                r"\b(?:deeply|intricately|inextricably|intimately|intrinsically) (?:linked|tied|connected|associated|intertwined|rooted|woven|bound)\b",
            ),
            ci(r"\binterplay (?:between|of)\b"),
            ci(r"\bintertwined\b"),
            ci(r"\binextricabl[ey]\b"),
        ],
        riders: weighted_ci(&[
            (
                r",\s+(?:highlighting|underscoring|emphasi[sz]ing|showcasing|reflecting|fostering|cementing|solidifying|symboli[sz]ing|signall?ing|reinforcing|illustrating)\s+(?:the|its|their|a|an|how|that|his|her|our|your|this|these|why|what|both)\b",
                2.0,
            ),
            (
                r",\s+(?:ensuring|demonstrating|enabling|enhancing|contributing to|paving|shaping|driving|empowering|facilitating|promoting|cultivating|representing)\s+(?:that|the|its|their|a|an|how|his|her|our|your|this|these|better|greater)\b",
                0.5,
            ),
        ]),
        sales: vec![
            ci(r"\bnestled (?:in|within|among|between|at)\b"),
            ci(r"\bin the heart of\b"),
            ci(r"\bbreathtaking\b"),
            ci(r"\bstunning(?:ly)?\b"),
            ci(r"\bunparalleled\b"),
            ci(r"\bunrivall?ed\b"),
            ci(r"\bsecond[- ]to[- ]none\b"),
            ci(
                r"\b(?:top[- ]notch|industry[- ]leading|next[- ]generation|mission[- ]critical|one[- ]stop[- ]shop)\b",
            ),
            ci(
                r"\bnext[- ]level (?:experience|performance|power|quality|speed|results|solutions?|tools?|technology|productivity)\b",
            ),
            ci(r"\btake (?:your|the|it|things) [^.!?]{0,25}to the next level\b"),
            ci(r"\bat your fingertips\b"),
            ci(r"\blook no further\b"),
            ci(r"\bunlock the full potential\b"),
            ci(r"\btailored to (?:your|their|the) (?:needs|requirements|goals)\b"),
            ci(r"\bso you can focus on what (?:really )?matters\b"),
            ci(r"\bperfect for (?:anyone|everyone|those)\b"),
            ci(r"\bwhether you['’]re looking (?:to|for)\b"),
            ci(
                r"\bwe(?:['’]re| are) (?:thrilled|excited|delighted|proud|pleased) to (?:announce|introduce|share|present|unveil)\b",
            ),
            ci(
                r"\b(?:powerful (?:and|yet) (?:intuitive|simple|flexible|easy)|intuitive (?:and|yet) powerful)\b",
            ),
        ],
        authority: vec![
            ci(
                r"\b(?:experts|researchers|analysts|scholars|observers|critics|commentators|industry (?:leaders|experts|observers)) (?:argue|say|agree|believe|note|suggest|have noted|have argued|warn|point out|consider)\b",
            ),
            ci(
                r"\b(?:studies|research|surveys|reports) (?:show|shows|suggest|suggests|indicate|indicates|reveal|reveals|demonstrate|demonstrates|have shown|has shown)\b",
            ),
            ci(r"\b(?:industry|market|analyst) reports\b"),
            ci(r"\bmany (?:believe|argue|consider|say|experts)\b"),
            ci(
                r"\bit is (?:widely|generally|commonly) (?:believed|known|recognized|recognised|regarded|acknowledged|accepted|considered)\b",
            ),
            ci(
                r"\bis (?:widely|generally|commonly) (?:regarded|considered|recognized|recognised|seen|viewed|acknowledged) as\b",
            ),
            ci(r"\baccording to (?:some|many|experts|industry|observers|critics|analysts)\b"),
            ci(r"\bhas been (?:described|called|hailed|praised|lauded) as\b"),
            ci(r"\bis (?:often|frequently) (?:described|called|hailed|seen|viewed) as\b"),
        ],
        copula: weighted_ci(&[
            (r"\b(?:serves|stands) as (?:a|an|the)\b", 1.5),
            (r"\bboasts? (?:a|an|the|over|more)\b", 1.5),
            (
                r"\b(?:embarks?|embarked|ventured?|ventures) (?:on|into)\b",
                1.5,
            ),
            (r"\bis home to\b", 1.0),
            (r"\bplays host to\b", 1.5),
            (
                r"\b(?:features?|offers?|provides?) (?:a|an) (?:wide|rich|robust|comprehensive|range|variety|array|suite|host|selection)\b",
                0.5,
            ),
            (r"\b(?:acts?|functions?) as (?:a|an|the)\b", 0.5),
        ]),
        generic_heading: ci(
            r"^(?:conclusion|final thoughts|key takeaways|takeaways|wrapping up|in summary|the bottom line|why it matters|looking ahead|the road ahead|what['’]s next|closing thoughts)\b",
        ),
        ui_fluff: weighted_ci(&[
            (
                r"\b(?:embark on|begin|start|continue|customi[sz]e|enhance|elevate|personali[sz]e|fine-tune|enjoy|unleash|discover) your (?:\w+ )?(?:journey|adventure|experience|story|quest|masterpiece|potential)\b",
                1.5,
            ),
            (r"\bon your (?:\w+ )?journey\b", 1.5),
            (r"\bunlock the (?:power|potential|magic|secrets?) of\b", 1.5),
            (
                r"\ba world of (?:possibilit(?:y|ies)|opportunit(?:y|ies)|wonders?|adventures?)\b",
                1.5,
            ),
            (r"\btake your \w+ to the next level\b", 1.5),
            (r"\bplease wait while we\b", 1.0),
            (r"\bawaits?\b", 1.0),
            (r"\bimmersive\b", 1.0),
            (r"\bmasterpiece\b", 1.0),
            (r"\bcurated\b", 1.0),
            (r"\bsuccessfully\b", 1.0),
            (r"\bit (?:looks|seems) like\b", 1.0),
            (r"\btruly\b", 0.75),
            (
                r"\b(?:meet the (?:talented|amazing|incredible|passionate|dedicated)|(?:talented|passionate|dedicated) team)\b",
                1.0,
            ),
            (r"\bplease note that\b", 0.75),
            (r"\bwe encountered\b", 1.0),
            (r"\birreversible and cannot be undone\b", 1.0),
            (r"\boptimal performance\b", 1.0),
        ]),
        stock_names: cs(
            r"\b(?:Elara(?: Voss)?|Kael(?:en)?|Seraphina|Elowen|Eldoria|Eldermere|Whispering (?:Woods|Forest))\b",
        ),
        fiction_cliches: weighted_ci(&[
            (r"\bwhispering (?:woods|forest|trees|winds?|shadows)\b", 1.0),
            (
                r"\bdance of (?:light|shadows?|light and (?:shadows?|dark(?:ness)?))\b",
                1.0,
            ),
            (r"\bthe air (?:was|hung) thick with\b", 1.0),
            (
                r"\bshivers? (?:ran|crept|raced|went) down (?:her|his|their) spine\b",
                1.0,
            ),
            (r"\blittle did (?:she|he|they) know\b", 1.0),
            (
                r"\bbreath (?:she|he|they) (?:didn['’]t|hadn['’]t) (?:know|realized)\b",
                1.0,
            ),
            (r"\bancient (?:magic|secrets|evil|power)\b", 1.0),
            (r"\bforgotten secrets\b", 1.0),
            (r"\bcountless (?:ages|generations|years|centuries)\b", 1.0),
            (
                r"\b(?:this|that) (?:was|is) (?:only|just) the beginning\b",
                1.0,
            ),
            (r"\bonly (?:just )?the beginning\b", 1.0),
        ]),
        semicolon: vec![cs(";")],
        wordy: vocab::WORDY_PHRASES
            .iter()
            .map(|(source, swap)| (ci(&format!(r"\b{source}\b")), (*swap).to_owned()))
            .collect(),
        plain: vocab::PLAIN_WORDS
            .iter()
            .map(|(source, swap)| (ci(&format!(r"\b{source}\b")), (*swap).to_owned()))
            .collect(),
        idioms: vocab::IDIOMS
            .iter()
            .map(|source| ci(&format!(r"\b{source}\b")))
            .collect(),
        nominalization: ci(&vocab::nominalization_pattern()),
        passive: ci(
            r"\b(?:is|are|was|were|be|been|being)\s+(?:(?:also|then|already|always|never|often|usually|automatically|manually|currently|first|not|n't|still|only)\s+)*([a-z]{3,}ed|built|made|shown|given|run|set|sent|kept|held|read|written|taken|known|seen|found|chosen|spoken|broken|hidden|stolen|struck|lost|left|paid|put|told|thought|understood|begun|drawn|driven|grown|led|met|spent|won|forgotten|eaten|beaten|fallen|frozen|shaken|torn|worn)\b(?:\s+by\b)?",
        ),
        modal: vec![ci(r"\b(?:should|may|might|could|would)\b")],
        vague_errors: vec![
            ci(r"\bsomething went wrong\b"),
            ci(r"\ban? (?:unexpected |unknown )?error (?:has )?occurred\b"),
            ci(r"^(?:oops|whoops|uh[- ]oh)\b"),
            ci(r"\bplease try again later\b"),
        ],
        click_here: vec![ci(r"\bclick here\b"), ci(r"\bread more here\b")],
        courtesy: weighted_ci(&[
            (
                r"\bthank(?:s| you) (?:so|very) much for (?:reaching out|contacting (?:us|me)|getting in touch|your (?:email|message|inquiry|enquiry|interest|feedback|report))\b",
                1.0,
            ),
            (
                r"\bthank(?:s| you) (?:again )?for your (?:patience|understanding|cooperation|support)(?: and (?:patience|understanding|cooperation|support))?\b",
                1.0,
            ),
            (
                r"\bthank you for taking the time to (?:consider|review|read|reach out|share|write|contact|respond)\b",
                1.0,
            ),
            (
                r"\b(?:(?:i|we)(?: (?:truly|sincerely|deeply|really|do))? )?apologi[sz]e for (?:any|the|this) (?:inconvenience|confusion|frustration|trouble|disruption)(?: (?:this|that|it) (?:may have|might have|has) caused| caused)?\b",
                2.0,
            ),
            (
                r"\b(?:sorry|apologies) for (?:any|the) (?:inconvenience|frustration|trouble)\b",
                1.5,
            ),
            (
                r"\bi (?:completely|totally|fully|truly|really|can certainly|can definitely) understand how (?:frustrating|disappointing|confusing|stressful|annoying|upsetting|difficult|inconvenient|worrying)\b",
                2.0,
            ),
            (
                r"\bi (?:completely |totally |fully |truly |really )?understand (?:your|the) (?:frustration|concern|disappointment|confusion)s?\b",
                1.5,
            ),
            (
                r"\bi can (?:only )?imagine how (?:frustrating|difficult|stressful|upsetting|disappointing)\b",
                1.5,
            ),
            (r"\brest assured\b", 1.5),
            (
                r"\bi (?:want|would like|wanted) to (?:assure|reassure) you\b",
                1.5,
            ),
            (
                r"\bwe take (?:this|your|the) (?:\w+ ){0,3}?(?:very |extremely |incredibly )?seriously\b",
                1.5,
            ),
            (
                r"\bwe (?:truly |really |deeply |greatly |highly |sincerely )?(?:value|appreciate) your (?:business|feedback|patience|input|loyalty|support|understanding)\b",
                1.5,
            ),
            (
                r"\b(?:we(?:['’]re| are)|i(?:['’]m| am)) (?:fully |always |deeply |truly |strongly )?committed to (?:providing|delivering|ensuring|offering)(?: you(?: with)?)? (?:the best|an? (?:seamless|great|world-class|positive|better|high-quality|excellent|exceptional|outstanding)|excellent|exceptional|high[- ]quality)\b",
                2.0,
            ),
            (
                r"\byour (?:satisfaction|feedback|experience|privacy|security|success) (?:is|are) (?:our|of) (?:top|utmost|highest|paramount) (?:priority|importance)\b",
                2.0,
            ),
            (
                r"\bthe best possible (?:experience|service|support|solution|outcome)\b",
                1.5,
            ),
            (
                r"\b(?:if|should|in case) you (?:have|need|require) any (?:further|additional|other|more) (?:questions|concerns|queries|issues|assistance|help)(?: or (?:questions|concerns|comments|feedback))?\b",
                1.5,
            ),
            (
                r"\bwe look forward to (?:hearing from you|serving you|assisting you|helping you|working with you|welcoming you)\b",
                1.0,
            ),
            (
                r"\bi hope (?:this (?:email|message|note) finds you(?: well)?|you(?:['’]re| are) (?:doing|having) (?:well|a (?:great|wonderful|good)))\b",
                1.5,
            ),
            (r"\bi (?:am|['’]m) writing to express\b", 1.5),
            (
                r"\bi (?:am|['’]m) writing to (?:inquire|enquire|follow up|let you know|inform you|reach out)\b",
                0.75,
            ),
            (r"\bi wanted to (?:reach out|touch base|circle back)\b", 1.0),
            (
                r"\bi wanted to (?:provide|share|give) (?:you |everyone |the team )?(?:with )?(?:an? )?(?:quick |brief |short )?(?:update|overview|summary)\b",
                1.25,
            ),
            (
                r"\bi(?:['’]m| am) (?:so |really |truly |very |incredibly )?excited to (?:share|announce|introduce|present)\b",
                1.25,
            ),
            (
                r"\bthanks? (?:for|to) (?:all )?(?:your|everyone['’]s|the team['’]s) (?:hard work|dedication|efforts|support)(?: and (?:hard work|dedication|efforts|support))?\b",
                1.25,
            ),
            (r"\b(?:it['’]s|is) truly appreciated\b", 1.0),
            (r"\bany questions or concerns\b", 1.0),
            (
                r"\bi(?:['’]m| am) (?:so |really |truly |very )?sorry to hear (?:that|about)\b",
                0.75,
            ),
            (
                r"\b(?:that|this|it) (?:must|has to|can) be (?:really |so |very |incredibly |extremely )?(?:frustrating|disappointing|stressful|upsetting|confusing|annoying)\b",
                1.5,
            ),
            (r"\bwe['’]re here to help\b", 1.0),
        ]),
        self_promotion: weighted_ci(&[
            (
                r"\b(?:proven|demonstrated|consistent|strong|solid|impressive|extensive) track record\b",
                1.5,
            ),
            (
                r"\b(?:results|detail|goal|customer)[- ](?:driven|oriented|focused)\b",
                1.25,
            ),
            (
                r"\b(?:strong|excellent|exceptional|outstanding|effective) (?:communicator|communication skills|interpersonal skills|work ethic|problem[- ]solving skills|leadership skills|organi[sz]ational skills|analytical skills)\b",
                1.5,
            ),
            (r"\b(?:collaborative )?team player\b", 1.5),
            (
                r"\b(?:thrives?|thriving|excel(?:s)?|flourish(?:es)?) in (?:an? )?(?:fast[- ]paced|dynamic|high[- ]pressure|collaborative|ever[- ]changing)(?: and (?:fast[- ]paced|dynamic|collaborative))? (?:environments?|settings?|workplaces?|teams?)\b",
                1.5,
            ),
            (
                r"\b(?:passion|passionate|enthusiasm) (?:for|about) (?:solving|driving|building|delivering|creating|innovation|technology|helping|making|learning)\b",
                1.25,
            ),
            (
                r"\b(?:driving|driven|drive|create|creating|deliver(?:ing)?|make|making|have|having) an? (?:meaningful|lasting|positive|significant|tangible) impact\b",
                1.5,
            ),
            (
                r"\bdriving (?:meaningful|lasting|positive|significant|tangible) impact\b",
                1.5,
            ),
            (
                r"\b(?:valuable|strong|great|excellent) (?:addition|asset|fit) (?:to|for) (?:your|the|any) (?:team|organi[sz]ation|company)\b",
                1.5,
            ),
            (
                r"\b(?:my|the) (?:skills|experience|background|qualifications|expertise)(?: and (?:skills|experience|background|qualifications|expertise))? (?:align|aligns|match|matches) (?:perfectly|well|closely|seamlessly) with\b",
                1.5,
            ),
            (r"\bi am (?:confident|certain|sure) that (?:i|my)\b", 1.0),
            (
                r"\bmy (?:enthusiastic|keen|strong|sincere|genuine|deep) (?:interest|enthusiasm|excitement)\b",
                2.0,
            ),
            (r"\beager to contribute (?:to|my)\b", 1.0),
            (r"\bcontinued success\b", 1.0),
            (
                r"\b(?:i (?:would|['’]d) (?:welcome|love|appreciate)|i look forward to|looking forward to) the (?:opportunity|chance) to\b",
                1.0,
            ),
            (
                r"\b(?:make|making|made) an? (?:meaningful|valuable|significant|positive|lasting) contribution\b",
                1.5,
            ),
            (r"\bbridge the gap (?:between|from)\b", 1.0),
            (
                r"\bcontribute to (?:your|the) (?:team|company|organi[sz]ation)['’]s (?:success|growth|mission|goals)\b",
                1.25,
            ),
            (
                r"\bbring (?:my|our) (?:skills|experience|expertise|passion)(?: and (?:skills|experience|expertise|passion))? to\b",
                1.25,
            ),
            (
                r"\b(?:commitment|dedication) to (?:innovation|excellence|quality|sustainability|customer (?:satisfaction|success))\b",
                1.25,
            ),
        ]),
    }
}

// ---- detections ----

fn just_but_hits(text: &str) -> Vec<Hit> {
    let data = data();
    let mut hits = Vec::new();
    for m in data.just_but.find_iter(text) {
        let after = &text[m.end()..];
        let window = match after.find(['.', '!', '?']) {
            Some(index) => &after[..index],
            None => after,
        };
        let found = data.just_but_terminator.find(window);
        if found.is_some_and(|f| window[..f.start()].chars().count() <= 120) {
            hits.push(Hit::new(m.start(), m.len(), m.as_str()));
        }
    }
    hits
}

fn negative_parallelism(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let block = ctx.block.unwrap();
    let data = data();
    let mut hits = just_but_hits(&block.text);
    hits.extend(regex_hits(
        &[data.not_x_its_y.clone(), data.no_no_just.clone()],
        &block.text,
    ));
    for span in &block.spans {
        for (pattern, weight) in &data.rather_than {
            for m in pattern.find_iter(&span.text) {
                hits.push(Hit::weighted(
                    span.start + m.start(),
                    m.len(),
                    m.as_str(),
                    *weight,
                ));
            }
        }
    }
    for pair in block.spans.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if data.prev_negates.is_match(&a.text) && data.next_reveals.is_match(&b.text) {
            hits.push(Hit::new(a.start, b.end - a.start, ""));
        }
    }
    drop_overlaps(hits)
}

fn one_line_closer(block: &Block) -> Vec<Hit> {
    let data = data();
    let mut hits = sentence_hits(&data.closers, block);
    hits.extend(regex_hits(
        std::slice::from_ref(&data.every_single),
        &block.text,
    ));
    drop_overlaps(hits)
}

fn staccato(block: &Block) -> Vec<Hit> {
    if block.kind != BlockType::Paragraph {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (start, end) in runs_of(&block.spans, |span| words_in(&span.text) <= 4, 3) {
        let spans = &block.spans[start..end];
        if spans.iter().all(|span| is_instruction(&span.text)) {
            continue;
        }
        hits.push(Hit::new(
            spans[0].start,
            spans.last().unwrap().end - spans[0].start,
            "",
        ));
    }
    hits
}

fn staged_runup(block: &Block) -> Vec<Hit> {
    let data = data();
    let mut hits = weighted_hits(&data.runups, &block.text);
    hits.extend(sentence_hits(&data.runup_sentences, block));
    drop_overlaps(hits)
}

fn triad(block: &Block) -> Vec<Hit> {
    let data = data();
    let mut hits = Vec::new();
    for caps in data.triad.captures_iter(&block.text) {
        let words: Vec<String> = (1..=3)
            .map(|i| caps.get(i).map_or("", |m| m.as_str()).to_lowercase())
            .collect();
        if words.iter().all(|word| is_adjective(word))
            || words.iter().all(|word| is_abstract_noun(word))
        {
            let whole = caps.get(0).unwrap();
            hits.push(Hit::new(whole.start(), whole.len(), ""));
        }
    }
    hits
}

const AI_ADJECTIVES: &str = "fast simple clean clear strong safe easy flexible powerful reliable scalable secure efficient intuitive seamless robust modern lightweight fun engaging accessible smart elegant fresh bold sleek lean quick cheap affordable friendly practical dependable consistent responsive customizable portable open transparent";

fn is_adjective(word: &str) -> bool {
    let word = word.to_lowercase();
    let set: HashSet<&str> = AI_ADJECTIVES.split(' ').collect();
    set.contains(word.as_str())
        || (word.chars().count() > 4 && data().adjective_end.is_match(&word))
}

fn is_abstract_noun(word: &str) -> bool {
    let word = word.to_lowercase();
    word.chars().count() > 5 && data().abstract_end.is_match(&word)
}

fn repeated_openings(block: &Block) -> Vec<Hit> {
    if block.kind != BlockType::Paragraph {
        return Vec::new();
    }
    let firsts: Vec<Option<String>> = block
        .spans
        .iter()
        .map(|span| first_word(&span.text))
        .collect();
    let openers: HashSet<&str> = [
        "it", "this", "that", "they", "we", "you", "i", "he", "she", "there", "these", "our",
        "its", "each",
    ]
    .into_iter()
    .collect();
    let mut hits = Vec::new();
    let mut i = 0;
    while i < firsts.len() {
        let Some(word) = firsts[i].as_deref() else {
            i += 1;
            continue;
        };
        if openers.contains(word)
            && firsts
                .get(i + 1)
                .is_some_and(|next| next.as_deref() == Some(word))
            && firsts
                .get(i + 2)
                .is_some_and(|next| next.as_deref() == Some(word))
        {
            let mut end = i + 3;
            while end < firsts.len() && firsts[end].as_deref() == Some(word) {
                end += 1;
            }
            hits.push(Hit::new(
                block.spans[i].start,
                block.spans[end - 1].end - block.spans[i].start,
                "",
            ));
            i = end;
        } else {
            i += 1;
        }
    }
    hits
}

fn in_lone_dash_cell(text: &str, hit: &Hit) -> bool {
    const SEPARATOR: &str = " · ";
    let before = text[..hit.index].rfind(SEPARATOR);
    let after = text[hit.index + hit.length..].find(SEPARATOR);
    let start = before.map_or(0, |index| index + SEPARATOR.len());
    let end = after.map_or(text.len(), |index| hit.index + hit.length + index);
    data().lone_dash.is_match(text[start..end].trim())
}

fn separates_label(block: &Block, hit: &Hit) -> bool {
    let label = &block.text[..hit.index];
    let is_label = words_in(label) <= 8 || label.trim_end().ends_with('?');
    is_label && !(block.bold_label && hit.text == "—")
}

fn dash_hits(block: &Block) -> Vec<Hit> {
    let data = data();
    if data.cjk.is_match(&block.text) {
        return Vec::new();
    }
    let mut hits: Vec<Hit> = data
        .em_dash
        .find_iter(&block.text)
        .map(|m| Hit::weighted(m.start(), m.len(), m.as_str(), 1.0))
        .collect();
    let text = &block.text;
    for m in data.spaced_dash.find_iter(text) {
        let before = text[..m.start()].chars().next_back();
        let after = text[m.end()..].chars().next();
        let digit_before = before.is_some_and(|c| c.is_ascii_digit());
        let digit_after = after.is_some_and(|c| c.is_ascii_digit());
        if !digit_before && !digit_after {
            hits.push(Hit::weighted(m.start(), m.len(), m.as_str(), 0.5));
        }
    }
    let mut hits = drop_overlaps(hits);
    if block.kind == BlockType::TableRow {
        hits.retain(|hit| !in_lone_dash_cell(text, hit));
    } else if block.kind == BlockType::ListItem
        && !hits.is_empty()
        && separates_label(block, &hits[0])
    {
        hits.remove(0);
    }
    hits
}

fn chatbot_residue(block: &Block) -> Vec<Hit> {
    let data = data();
    let mut hits: Vec<Hit> = weighted_hits(&data.residue, &block.text)
        .into_iter()
        .filter(|hit| {
            let lower = hit.text.to_lowercase();
            !(lower.starts_with("i apologi")
                && data
                    .residue_exclude
                    .is_match(&block.text[hit.index + hit.length..]))
        })
        .collect();
    for mut hit in sentence_hits(&data.residue_openers, block) {
        hit.weight = Some(3.0);
        hits.push(hit);
    }
    drop_overlaps(hits)
}

fn uniform_rhythm(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let counts = prose_sentence_counts(ctx.blocks);
    if counts.len() < 10 {
        return Vec::new();
    }
    let m = mean(&counts);
    let spread = stdev(&counts);
    if !(5.0..=26.0).contains(&m) || spread / m >= 0.3 {
        return Vec::new();
    }
    let line = ctx
        .blocks
        .iter()
        .find(|block| block.kind == BlockType::Paragraph)
        .map_or(1, |block| block.line);
    vec![Hit {
        index: 0,
        length: 0,
        text: String::new(),
        weight: None,
        note: None,
        quote: Some(format!(
            "{} sentences, mean {} words, spread {}",
            counts.len(),
            to_fixed1(m),
            to_fixed1(spread)
        )),
        line: Some(line),
    }]
}

fn is_emoji(c: char) -> bool {
    let code = c as u32;
    (0x1F000..=0x1FAFF).contains(&code)
        || (0x2600..=0x27BF).contains(&code)
        || (0x2B00..=0x2BFF).contains(&code)
        || (0x1F1E6..=0x1F1FF).contains(&code)
        || (0x2190..=0x21FF).contains(&code)
        || (0x2300..=0x23FF).contains(&code)
        || (0x25A0..=0x25FF).contains(&code)
}

fn emoji_decoration(block: &Block) -> Vec<Hit> {
    let found: Vec<(usize, char)> = block
        .text
        .char_indices()
        .filter(|(_, c)| is_emoji(*c))
        .collect();
    if found.is_empty() {
        return Vec::new();
    }
    let leading =
        found[0].0 == 0 && (block.kind == BlockType::Heading || block.kind == BlockType::ListItem);
    if leading || found.len() >= 3 {
        let (index, c) = found[0];
        vec![Hit::new(index, c.len_utf8(), c.to_string())]
    } else {
        Vec::new()
    }
}

fn stock_vocabulary(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let block = ctx.block.unwrap();
    let found = find_vocab(&block.text, ctx.profile);
    let strong: Vec<&vocab::Found> = found.iter().filter(|f| f.tier == "strong").collect();
    let medium: Vec<&vocab::Found> = found.iter().filter(|f| f.tier == "medium").collect();
    let soft: Vec<&vocab::Found> = found.iter().filter(|f| f.tier == "soft").collect();
    let distinct: HashSet<&str> = found.iter().map(|f| f.word.as_str()).collect();
    let medium_words: HashSet<&str> = medium.iter().map(|f| f.word.as_str()).collect();
    let mut hits: Vec<Hit> = strong
        .iter()
        .map(|f| Hit::weighted(f.index, f.length, f.word.clone(), 2.0))
        .collect();
    if !strong.is_empty() || medium_words.len() >= 2 {
        hits.extend(
            medium
                .iter()
                .map(|f| Hit::weighted(f.index, f.length, f.word.clone(), 1.0)),
        );
    }
    if distinct.len() >= 3 {
        hits.extend(
            soft.iter()
                .map(|f| Hit::weighted(f.index, f.length, f.word.clone(), 0.5)),
        );
    }
    hits
}

fn borrowed_authority(block: &Block) -> Vec<Hit> {
    let hits = regex_hits(&data().authority, &block.text);
    hits.into_iter()
        .filter(|hit| {
            let span = block
                .spans
                .iter()
                .find(|span| hit.index >= span.start && hit.index < span.end);
            !(span.is_some_and(|span| has_citation(&span.text)))
        })
        .collect()
}

fn bold_decoration(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let blocks = ctx.blocks;
    let mut hits = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=blocks.len() {
        let ok = i < blocks.len() && blocks[i].kind == BlockType::ListItem && blocks[i].bold_label;
        if ok && start.is_none() {
            start = Some(i);
        }
        if !ok {
            if let Some(first) = start
                && i - first >= 3
            {
                let line = blocks[first].line;
                let quote: String = blocks[first].text.chars().take(80).collect();
                hits.push(document_hit(line, quote));
            }
            start = None;
        }
    }
    for block in blocks {
        if block.kind == BlockType::Paragraph
            && block.bold_count >= 4
            && block.bold_count as f64 / words_in(&block.text) as f64 > 1.0 / 30.0
        {
            hits.push(document_hit(
                block.line,
                format!(
                    "{} bold spans in {} words",
                    block.bold_count,
                    words_in(&block.text)
                ),
            ));
        }
    }
    hits
}

fn heading_case(block: &Block) -> Vec<Hit> {
    if block.level >= 2 && is_title_case(&block.text) {
        vec![Hit::new(0, block.text.len(), "")]
    } else {
        Vec::new()
    }
}

const SMALL_WORDS: &[&str] = &[
    "a", "an", "the", "and", "but", "or", "for", "nor", "on", "at", "to", "from", "by", "of", "in",
    "with", "as", "vs", "via", "per", "is", "are", "be", "it", "if", "up",
];

fn is_title_case(text: &str) -> bool {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' || c == ' ' || c == '-' {
                c
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<&str> = cleaned
        .split_whitespace()
        .filter(|word| !word.is_empty())
        .collect();
    if words.len() < 3 {
        return false;
    }
    let significant: Vec<&str> = words[1..]
        .iter()
        .copied()
        .filter(|word| {
            word.chars().count() > 2 && !SMALL_WORDS.contains(&word.to_lowercase().as_str())
        })
        .collect();
    if significant.len() < 2 {
        return false;
    }
    let capitalised = significant
        .iter()
        .filter(|word| word.chars().next().is_some_and(char::is_uppercase))
        .count();
    capitalised as f64 / significant.len() as f64 >= 0.8
}

fn heading_generic(block: &Block) -> Vec<Hit> {
    if data().generic_heading.is_match(&block.text) {
        vec![Hit::new(0, block.text.len(), "")]
    } else {
        Vec::new()
    }
}

fn heading_echo(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let blocks = ctx.blocks;
    let mut hits = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        let Some(next) = blocks.get(i + 1) else {
            break;
        };
        if block.kind != BlockType::Heading
            || next.kind != BlockType::Paragraph
            || next.spans.is_empty()
        {
            continue;
        }
        let words: Vec<String> = block
            .text
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == ' ' {
                    c
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if words.is_empty() || words.len() > 6 {
            continue;
        }
        let escaped: Vec<String> = words.iter().map(|word| escape_regex(word)).collect();
        let source = format!(
            r"^{}\s+(?:is|are)\s+(?:an?\s+)?(?:very\s+|extremely\s+|really\s+)?(?:important|crucial|essential|vital|critical|key|fundamental)\b",
            escaped.join(r"\s+")
        );
        let Ok(echo) = RegexBuilder::new(&source).case_insensitive(true).build() else {
            continue;
        };
        if echo.is_match(&next.spans[0].text) {
            let quote: String = next.spans[0].text.chars().take(80).collect();
            hits.push(document_hit(next.line, quote));
        }
    }
    hits
}

fn escape_regex(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn punctuation_monotony(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let prose: Vec<&Block> = ctx
        .blocks
        .iter()
        .filter(|block| block.kind == BlockType::Paragraph || block.kind == BlockType::Quote)
        .collect();
    let words: usize = prose.iter().map(|block| words_in(&block.text)).sum();
    if words < 250 || prose_sentence_counts(ctx.blocks).len() < 12 {
        return Vec::new();
    }
    let marks: usize = prose
        .iter()
        .map(|block| {
            block
                .text
                .chars()
                .filter(|c| matches!(c, ':' | ';' | '(' | ')' | '?' | '"' | '“' | '”' | '!'))
                .count()
        })
        .sum();
    if (marks as f64 / words as f64) * 1000.0 >= 4.0 {
        return Vec::new();
    }
    vec![document_hit(
        prose[0].line,
        format!("{marks} colons, questions, quotes or parentheses in {words} words"),
    )]
}

fn list_overuse(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let prose: Vec<&Block> = ctx
        .blocks
        .iter()
        .filter(|block| block.kind != BlockType::Heading)
        .collect();
    let items = prose
        .iter()
        .filter(|block| block.kind == BlockType::ListItem)
        .count();
    if items < 8 || items as f64 / prose.len().max(1) as f64 <= 0.6 {
        return Vec::new();
    }
    vec![document_hit(
        prose
            .iter()
            .find(|block| block.kind == BlockType::ListItem)
            .map_or(1, |block| block.line),
        format!("{items} of {} blocks are bullets", prose.len()),
    )]
}

fn contrast_closer(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let multi: Vec<&Block> = ctx
        .blocks
        .iter()
        .filter(|block| block.kind == BlockType::Paragraph && block.spans.len() >= 3)
        .collect();
    let closers: Vec<&&Block> = multi
        .iter()
        .filter(|block| {
            let last = block.spans.last().unwrap();
            let previous = block.spans.get(block.spans.len() - 2).unwrap();
            words_in(&last.text) <= 6
                && words_in(&previous.text) >= 12
                && !last.text.chars().any(|c| c.is_ascii_digit())
        })
        .collect();
    if closers.len() < 3 || closers.len() as f64 / (multi.len().max(1) as f64) < 0.4 {
        return Vec::new();
    }
    vec![document_hit(
        closers[0].line,
        format!(
            "{} of {} paragraphs end on a sentence of six words or fewer",
            closers.len(),
            multi.len()
        ),
    )]
}

fn exclamation_density(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let mut spans: Vec<(&Block, &super::model::Span)> = Vec::new();
    for block in ctx
        .blocks
        .iter()
        .filter(|block| block.kind != BlockType::Heading)
    {
        for span in &block.spans {
            spans.push((block, span));
        }
    }
    let bangs: Vec<&(&Block, &super::model::Span)> = spans
        .iter()
        .filter(|(_, span)| span.text.ends_with('!'))
        .collect();
    if bangs.len() < 3 || bangs.len() as f64 / (spans.len().max(1) as f64) < 0.25 {
        return Vec::new();
    }
    vec![document_hit(
        bangs[0].0.line,
        format!(
            "{} of {} sentences end with \"!\"",
            bangs.len(),
            spans.len()
        ),
    )]
}

fn document_hit(line: usize, quote: String) -> Hit {
    Hit {
        index: 0,
        length: 0,
        text: String::new(),
        weight: None,
        note: None,
        quote: Some(quote),
        line: Some(line),
    }
}

fn clustered_hits(entries: &[(Regex, f64)], blocks: &[Block]) -> Vec<Hit> {
    let mut strong = Vec::new();
    let mut mild = Vec::new();
    for block in blocks.iter().filter(|block| block.is_prose()) {
        for hit in weighted_hits(entries, &block.text) {
            let located = locate_outside(block, &hit);
            if hit.weight.unwrap_or(0.0) >= 1.5 {
                strong.push(located);
            } else {
                mild.push(located);
            }
        }
    }
    if mild.len() >= 2 {
        strong.extend(mild);
    }
    strong
}

fn locate_outside(block: &Block, hit: &Hit) -> Hit {
    let span = block
        .spans
        .iter()
        .find(|span| hit.index >= span.start && hit.index < span.end)
        .or_else(|| block.spans.first());
    let text = span.map_or(block.text.as_str(), |span| span.text.as_str());
    Hit {
        index: hit.index,
        length: hit.length,
        text: hit.text.clone(),
        weight: hit.weight,
        note: None,
        quote: Some(clip(text)),
        line: Some(block.locate(hit.index)),
    }
}

fn fiction_stock_name(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let mut seen: HashMap<String, Hit> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for block in ctx.blocks.iter().filter(|block| block.is_prose()) {
        for m in data().stock_names.find_iter(&block.text) {
            let key = m.as_str().split(' ').next().unwrap_or("").to_owned();
            if !seen.contains_key(&key) {
                let mut hit = document_hit(block.locate(m.start()), m.as_str().to_owned());
                hit.text = m.as_str().to_owned();
                seen.insert(key.clone(), hit);
                order.push(key);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|key| seen.remove(&key))
        .collect()
}

fn long_sentence(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let block = ctx.block.unwrap();
    if block.kind == BlockType::TableRow {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for span in &block.spans {
        let count = words_in(&span.text);
        let (warn, hard) = if is_instruction(&span.text) {
            ctx.limits.instruction
        } else {
            ctx.limits.description
        };
        if count > warn {
            hits.push(Hit {
                index: span.start,
                length: span.text.len(),
                text: String::new(),
                weight: Some(if count > hard { 1.0 } else { 0.5 }),
                note: Some(format!("{count} words, limit {warn}")),
                quote: None,
                line: None,
            });
        }
    }
    hits
}

fn wordy_phrase(block: &Block) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (pattern, swap) in &data().wordy {
        for m in pattern.find_iter(&block.text) {
            hits.push(Hit {
                index: m.start(),
                length: m.len(),
                text: String::new(),
                weight: None,
                note: Some(format!("use: {swap}")),
                quote: None,
                line: None,
            });
        }
    }
    hits
}

fn plain_word(block: &Block) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (pattern, swap) in &data().plain {
        for m in pattern.find_iter(&block.text) {
            hits.push(Hit {
                index: m.start(),
                length: m.len(),
                text: String::new(),
                weight: None,
                note: Some(format!("use: {swap}")),
                quote: None,
                line: None,
            });
        }
    }
    hits
}

fn nominalization(block: &Block) -> Vec<Hit> {
    regex_hits(&[data().nominalization.clone()], &block.text)
        .into_iter()
        .map(|hit| {
            let noun = hit
                .text
                .split_whitespace()
                .last()
                .unwrap_or("")
                .to_lowercase();
            let note = vocab::nominalization(&noun).map(|verb| format!("use the verb: {verb}"));
            Hit { note, ..hit }
        })
        .collect()
}

const NOT_PARTICIPLES: &str =
    "need speed seed feed bleed proceed succeed exceed indeed hundred bed red shed";
const ADJECTIVAL: &str = "based located related named called supposed tired excited interested worried concerned surprised pleased disappointed involved committed dedicated qualified experienced advanced limited complicated detailed embedded distributed devoted gifted married retired scared bored amazed shocked confused satisfied determined prepared aged crowded finished born gone done";
const STATE_PARTICIPLES: &str = "left set turned closed hidden locked unlocked selected checked enabled disabled connected signed logged stuck lost";

fn passive_voice(block: &Block) -> Vec<Hit> {
    let adjectival: HashSet<&str> = ADJECTIVAL.split(' ').collect();
    let not_participles: HashSet<&str> = NOT_PARTICIPLES.split(' ').collect();
    let state: HashSet<&str> = STATE_PARTICIPLES.split(' ').collect();
    let mut hits = Vec::new();
    for caps in data().passive.captures_iter(&block.text) {
        let whole = caps.get(0).unwrap();
        let participle = caps.get(1).unwrap().as_str().to_lowercase();
        if adjectival.contains(participle.as_str()) || not_participles.contains(participle.as_str())
        {
            continue;
        }
        if state.contains(participle.as_str()) && !whole.as_str().to_lowercase().ends_with("by") {
            continue;
        }
        hits.push(Hit::new(whole.start(), whole.len(), ""));
    }
    hits
}

fn paragraph_length(ctx: &RuleCtx<'_>) -> Vec<Hit> {
    let block = ctx.block.unwrap();
    if block.kind == BlockType::Paragraph && block.spans.len() > ctx.config.paragraph_sentences {
        vec![Hit {
            index: 0,
            length: block.text.len(),
            text: String::new(),
            weight: None,
            note: Some(format!(
                "{} sentences, limit {}",
                block.spans.len(),
                ctx.config.paragraph_sentences
            )),
            quote: None,
            line: None,
        }]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::markdown::parse_document;
    use crate::text::profiles::{profile, sentence_limits};

    fn hits(id: &str, source: &str) -> Vec<Hit> {
        let blocks = parse_document(source, false);
        let config = profile("docs").expect("profile");
        let limits = SentenceLimits {
            instruction: sentence_limits("docs", "standard", "instruction"),
            description: sentence_limits("docs", "standard", "description"),
        };
        let rule = rule_by_id(id).expect("rule");
        let ctx = RuleCtx {
            blocks: &blocks,
            profile: "docs",
            limits: &limits,
            config: &config,
            block: blocks.first(),
        };
        detect(rule, &ctx)
    }

    #[test]
    fn negative_parallelism_needs_a_reveal() {
        assert_eq!(
            hits(
                "negative-parallelism",
                "The task is not just faster but also cheaper."
            )
            .len(),
            1
        );
        assert!(hits("negative-parallelism", "The task is not just faster.").is_empty());
    }

    #[test]
    fn dashes_ignore_number_ranges() {
        assert_eq!(hits("dashes", "The build is fast—very fast.").len(), 1);
        assert!(hits("dashes", "The range 3 - 4 is fine.").is_empty());
    }

    #[test]
    fn dashes_do_not_split_multibyte_neighbours() {
        assert_eq!(hits("dashes", "café - bar").len(), 1);
        assert_eq!(hits("dashes", "“Title” - Author").len(), 1);
        assert_eq!(hits("dashes", "✅ - done").len(), 1);
    }
}

#[cfg(test)]
mod clip_tests {
    use super::clip;
    use std::time::{Duration, Instant};

    #[test]
    fn clip_keeps_167_units_and_an_ellipsis() {
        let text = "a".repeat(1000);
        let clipped = clip(&text);
        assert_eq!(clipped.chars().count(), 168);
        assert!(clipped.ends_with('…'));
        assert_eq!(clip("short"), "short");
    }

    #[test]
    fn clip_does_not_read_the_whole_text() {
        let text = "a".repeat(200_000);
        let start = Instant::now();
        for _ in 0..2000 {
            let _ = clip(&text);
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "took {:?}",
            start.elapsed()
        );
    }
}
