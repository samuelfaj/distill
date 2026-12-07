// Modified for Distill by Samuel Fajreldines, 2026.
//! Markdown cleaning and block parsing (upstream `lib/blocks.mjs`,
//! `lib/markdown.mjs`, `lib/fences.mjs`, `lib/tables.mjs`, `lib/icu.mjs`).

use std::sync::OnceLock;

use regex::Regex;

use super::model::{Block, BlockType, Locate, Span};
use super::text::split_sentences;

fn re(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).unwrap())
}

const NAMED_ENTITIES: &[(&str, &str)] = &[
    ("nbsp", " "),
    ("amp", "&"),
    ("lt", "<"),
    ("gt", ">"),
    ("quot", "\""),
    ("apos", "'"),
    ("copy", "©"),
    ("reg", "®"),
    ("trade", "™"),
    ("mdash", "—"),
    ("ndash", "–"),
    ("hellip", "…"),
    ("lsquo", "‘"),
    ("rsquo", "’"),
    ("ldquo", "“"),
    ("rdquo", "”"),
    ("laquo", "«"),
    ("raquo", "»"),
    ("middot", "·"),
    ("bull", "•"),
    ("times", "×"),
    ("rarr", "→"),
    ("larr", "←"),
];

fn entity_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(
        &RE,
        r"(?i)&(?:#((?-u:\d){1,7})|#x([0-9a-f]{1,6})|([a-z][a-z0-9]{1,9}));",
    )
}

fn decode_entities(text: &str) -> String {
    entity_regex()
        .replace_all(text, |caps: &regex::Captures<'_>| {
            if let Some(name) = caps.get(3) {
                let lower = name.as_str().to_lowercase();
                return NAMED_ENTITIES
                    .iter()
                    .find(|(key, _)| *key == lower)
                    .map_or(" ".to_owned(), |(_, value)| (*value).to_owned());
            }
            let code = caps
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .or_else(|| {
                    caps.get(2)
                        .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
                });
            match code.and_then(char::from_u32) {
                Some(c) if c as u32 > 0 => c.to_string(),
                _ => " ".to_owned(),
            }
        })
        .into_owned()
}

pub(crate) fn unwrap_links(text: &str) -> String {
    static IMAGE: OnceLock<Regex> = OnceLock::new();
    static LINK: OnceLock<Regex> = OnceLock::new();
    static REFERENCE: OnceLock<Regex> = OnceLock::new();
    let image = re(&IMAGE, r"!\[([^\[\]]*)\]\([^)\[\]]*\)");
    let link = re(&LINK, r"\[([^\[\]]+)\]\([^)\[\]]*\)");
    let reference = re(&REFERENCE, r"\[([^\[\]]+)\]\[[^\[\]]*\]");
    let text = image.replace_all(text, "$1");
    let text = link.replace_all(&text, "$1");
    reference.replace_all(&text, "$1").into_owned()
}

/// Code-span byte ranges, as CommonMark reads a single or double backtick span.
pub fn code_spans(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1 != '`' {
            i += 1;
            continue;
        }
        let start = chars[i].0;
        let mut end = None;
        if i + 1 < chars.len() && chars[i + 1].1 == '`' {
            let mut k = i + 2;
            while k < chars.len() {
                if chars[k].1 == '`' {
                    if k + 1 < chars.len() && chars[k + 1].1 == '`' {
                        end = Some(chars[k + 1].0 + 1);
                    }
                    break;
                }
                k += 1;
            }
        }
        if end.is_none() {
            let mut k = i + 1;
            let mut failed = false;
            while k < chars.len() {
                let c = chars[k].1;
                if c == '`' {
                    end = Some(chars[k].0 + 1);
                    break;
                }
                if c == '\n' {
                    let mut m = k + 1;
                    while m < chars.len() && (chars[m].1 == ' ' || chars[m].1 == '\t') {
                        m += 1;
                    }
                    if m >= chars.len() || chars[m].1 == '\n' {
                        failed = true;
                        break;
                    }
                    k = m;
                    continue;
                }
                k += 1;
            }
            if failed {
                end = None;
            }
        }
        if let Some(end) = end {
            spans.push((start, end));
            while i < chars.len() && chars[i].0 < end {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    spans
}

fn collapse_span_breaks(span: &str) -> String {
    static BREAK: OnceLock<Regex> = OnceLock::new();
    re(&BREAK, "[ \t\r]*\n[ \t\r]*")
        .replace_all(span, " ")
        .into_owned()
}

pub fn code_span_texts(text: &str) -> Vec<String> {
    code_spans(text)
        .into_iter()
        .map(|(start, end)| collapse_span_breaks(&text[start..end]))
        .collect()
}

fn replace_code_spans(text: &str) -> String {
    let spans = code_spans(text);
    if spans.is_empty() {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut cursor = 0;
    for (start, end) in spans {
        out.push_str(&text[cursor..start]);
        out.push_str("CODE");
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn remove_italic_stars(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' {
            let prev_ok = i == 0 || !(is_ascii_word(chars[i - 1]) || chars[i - 1] == '*');
            let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
            if prev_ok && next_ok {
                let mut j = i + 1;
                let mut matched = false;
                while j < chars.len() {
                    if chars[j] == '\n' {
                        break;
                    }
                    if chars[j] == '*' {
                        if j > i + 1 && !chars[j - 1].is_whitespace() {
                            let after_ok = j + 1 >= chars.len()
                                || !(is_ascii_word(chars[j + 1]) || chars[j + 1] == '*');
                            if after_ok {
                                out.extend(&chars[i + 1..j]);
                                i = j + 1;
                                matched = true;
                            }
                        }
                        break;
                    }
                    j += 1;
                }
                if matched {
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn remove_italic_underscores(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '_' {
            let prev_ok = i == 0 || !is_ascii_word(chars[i - 1]);
            let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
            if prev_ok && next_ok {
                let mut j = i + 1;
                let mut matched = false;
                while j < chars.len() {
                    if chars[j] == '\n' {
                        break;
                    }
                    if chars[j] == '_' {
                        if j > i + 1 && !chars[j - 1].is_whitespace() {
                            let after_ok = j + 1 >= chars.len() || !is_ascii_word(chars[j + 1]);
                            if after_ok {
                                out.extend(&chars[i + 1..j]);
                                i = j + 1;
                                matched = true;
                            }
                        }
                        break;
                    }
                    j += 1;
                }
                if matched {
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn clean_inline(text: &str) -> String {
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    static ANGLE_URL: OnceLock<Regex> = OnceLock::new();
    static BARE_URL: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static FOOTNOTE: OnceLock<Regex> = OnceLock::new();
    static MARKS: OnceLock<Regex> = OnceLock::new();
    let code = replace_code_spans(text);
    let text = unwrap_links(&code);
    let text = re(&COMMENT, r"<!--.*?-->").replace_all(&text, "");
    let text = re(&ANGLE_URL, r"<(?:https?|mailto):[^<>]+>").replace_all(&text, "URL");
    let text = re(&BARE_URL, r"https?://[^\s)\]>]+").replace_all(&text, "URL");
    let text = re(&TAG, r"</?[A-Za-z][^<>]*>").replace_all(&text, "");
    let text = re(&FOOTNOTE, r"\[\^[^\[\]]+\]").replace_all(&text, "");
    let text = re(&MARKS, r"\*\*|__|~~").replace_all(&text, "");
    let text = remove_italic_stars(&text);
    let text = remove_italic_underscores(&text);
    decode_entities(&text)
}

// ---- ICU braces ----

#[derive(Debug)]
pub(crate) struct Icu {
    pub name: String,
    pub kind: String,
    pub branches: Vec<(String, String)>,
}

pub(crate) struct Group {
    pub start: usize,
    pub end: usize,
    pub inner: String,
    pub icu: Option<Icu>,
}

pub(crate) fn groups_of(text: &str) -> Vec<Group> {
    let mut groups = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut blank = true;
    for (index, (byte, c)) in chars.iter().enumerate() {
        if *c == '\n' {
            if blank {
                depth = 0;
            }
            blank = true;
        } else if *c != ' ' && *c != '\t' && *c != '\r' {
            blank = false;
        }
        if *c == '{' {
            if depth == 0 {
                start = *byte;
            }
            depth += 1;
        } else if *c == '}' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                let inner = text[start + 1..*byte].to_owned();
                let icu = parse_icu(&inner);
                let _ = index;
                groups.push(Group {
                    start,
                    end: byte + 1,
                    inner,
                    icu,
                });
            }
        }
    }
    groups
}

fn parse_icu(inner: &str) -> Option<Icu> {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head = re(
        &HEAD,
        r"^\s*([A-Za-z0-9_.]+)\s*,\s*(plural|select|selectordinal|number|date|time)(?-u:\b)\s*(?:,\s*)?",
    );
    let caps = head.captures(inner)?;
    let name = caps.get(1)?.as_str().to_owned();
    let kind = caps.get(2)?.as_str().to_owned();
    let branches = if matches!(kind.as_str(), "plural" | "select" | "selectordinal") {
        parse_branches(&inner[caps.get(0)?.end()..])
    } else {
        Vec::new()
    };
    Some(Icu {
        name,
        kind,
        branches,
    })
}

fn parse_branches(source: &str) -> Vec<(String, String)> {
    static SELECTOR: OnceLock<Regex> = OnceLock::new();
    let selector = re(&SELECTOR, r"^\s*([^\s{}]+)\s*");
    let mut branches = Vec::new();
    let mut at = 0usize;
    while at < source.len() {
        let Some(caps) = selector.captures(&source[at..]) else {
            break;
        };
        let whole = caps.get(0).unwrap();
        at += whole.end();
        let rest = &source[at..];
        if !rest.starts_with('{') {
            if is_offset(&caps[1]) {
                continue;
            }
            return Vec::new();
        }
        let Some(close) = closing_brace(&source[at..]) else {
            return Vec::new();
        };
        branches.push((caps[1].to_owned(), source[at + 1..at + close].to_owned()));
        at += close + 1;
    }
    branches
}

fn is_offset(selector: &str) -> bool {
    static OFFSET: OnceLock<Regex> = OnceLock::new();
    re(&OFFSET, r"^offset:(?-u:\d)+$").is_match(selector)
}

fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, c) in text.char_indices() {
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

pub(crate) fn visible_text(text: &str, plain: &str, branches: bool) -> String {
    let mut out = String::new();
    let mut cursor = 0usize;
    for group in groups_of(text) {
        out.push_str(&text[cursor..group.start]);
        match (&group.icu, branches) {
            (Some(icu), true) if !icu.branches.is_empty() => {
                let mut joined = String::new();
                for (_, body) in &icu.branches {
                    let source = if icu.kind == "select" {
                        body.clone()
                    } else {
                        body.replace('#', plain)
                    };
                    let body_text = visible_text(&source, plain, true);
                    if joined.is_empty() {
                        joined = body_text;
                    } else {
                        let end = joined.trim_end();
                        if end.ends_with('.')
                            || end.ends_with('!')
                            || end.ends_with('?')
                            || end.ends_with('…')
                        {
                            joined = format!("{joined} {body_text}");
                        } else {
                            joined = format!("{joined}. {body_text}");
                        }
                    }
                }
                out.push_str(&joined);
            }
            _ => out.push_str(plain),
        }
        cursor = group.end;
    }
    out.push_str(&text[cursor..]);
    out
}

pub fn mask_placeholders(text: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static BBCODE: OnceLock<Regex> = OnceLock::new();
    static STRING_MARKUP: OnceLock<Regex> = OnceLock::new();
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let text = visible_text(text, "X", true);
    let tokens = super::facts::placeholder_matches(&text, true);
    let text = super::facts::replace_matches(&text, &tokens, "X");
    let text = re(&STRING_MARKUP, super::facts::string_markup_source()).replace_all(&text, "");
    let text = re(&TAG, r"</?[A-Za-z][^<>]*>").replace_all(&text, "");
    let text = re(&BBCODE, r"(?i)\[/?(?:b|i|u|color[^\[\]]*)\]").replace_all(&text, "");
    re(&SPACE, r"\s+").replace_all(&text, " ").trim().to_owned()
}

pub fn string_unit(value: &str, line: usize, key: Option<String>) -> Block {
    let text = clean_inline(&mask_placeholders(value)).trim().to_owned();
    let has_code = text.contains("CODE");
    let sentences = split_sentences(&text);
    with_spans(
        Block {
            kind: BlockType::String,
            line,
            level: 0,
            bold_label: false,
            raw: value.to_owned(),
            text,
            bold_count: 0,
            spans: Vec::new(),
            locate: Locate::Fixed(line),
            key,
            has_code,
        },
        &sentences,
    )
}

fn with_spans(mut block: Block, sentences: &[String]) -> Block {
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    for sentence in sentences {
        if let Some(start) = block.text[cursor..].find(sentence.as_str()) {
            let start = cursor + start;
            spans.push(Span {
                start,
                end: start + sentence.len(),
                text: sentence.clone(),
            });
            cursor = start + sentence.len();
        }
    }
    block.spans = spans;
    block
}

pub fn line_units(source: &str) -> Vec<Block> {
    let text = source.replace("\r\n", "\n").replace('\r', "\n");
    text.split('\n')
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| string_unit(line, index + 1, None))
        .collect()
}

// ---- fences and tables ----

#[derive(Clone, Debug)]
struct Fence {
    char: char,
    length: usize,
    quoted: bool,
    loose: bool,
}

fn quote_prefix(line: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = re(&RE, r"^ {0,3}(?:>[ \t]?)+");
    re.find(line).map(|m| m.as_str().to_owned())
}

fn indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn unquote(line: &str) -> (bool, String) {
    match quote_prefix(line) {
        Some(prefix) => (true, line[prefix.len()..].to_owned()),
        None => (false, line.to_owned()),
    }
}

fn fence_opener(line: &str, list_indent: Option<usize>) -> Option<Fence> {
    let (quoted, rest) = unquote(line);
    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0;
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    let indent: String = chars[..i].iter().collect();
    if i >= chars.len() {
        return None;
    }
    let marker = chars[i];
    if marker != '`' && marker != '~' {
        return None;
    }
    let mut length = 0usize;
    while i + length < chars.len() && chars[i + length] == marker {
        length += 1;
    }
    if length < 3 {
        return None;
    }
    if marker == '`' {
        let after: String = chars[i + length..].iter().collect();
        if after.contains('`') {
            return None;
        }
    }
    let loose = list_indent.is_some() && !quoted;
    let limit = if loose {
        list_indent.unwrap_or(0).saturating_add(3)
    } else {
        3
    };
    if indent_width(&indent) > limit {
        return None;
    }
    Some(Fence {
        char: marker,
        length,
        quoted,
        loose,
    })
}

fn closes_fence(line: &str, fence: &Fence) -> bool {
    static END: OnceLock<Regex> = OnceLock::new();
    let re = re(&END, r"^([ \t]*)(`{3,}|~{3,})[ \t]*$");
    let target = if fence.quoted {
        unquote(line).1
    } else {
        line.to_owned()
    };
    let Some(caps) = re.captures(&target) else {
        return false;
    };
    let run = caps.get(2).unwrap().as_str();
    run.starts_with(fence.char)
        && run.len() >= fence.length
        && (fence.loose || indent_width(caps.get(1).unwrap().as_str()) <= 3)
}

pub(crate) fn delimiter_row(line: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$").is_match(line)
}

pub(crate) fn cell_texts(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    let mut cells = Vec::new();
    let mut current = String::new();
    let chars = trimmed.chars().peekable();
    let mut previous = '\0';
    for c in chars {
        if c == '|' && previous != '\\' {
            cells.push(current.clone());
            current.clear();
        } else {
            current.push(c);
        }
        previous = c;
    }
    cells.push(current);
    cells
}

pub(crate) fn table_row_flags(lines: &[String]) -> Vec<bool> {
    static ENDS_TABLE: OnceLock<Vec<Regex>> = OnceLock::new();
    static PIPED: OnceLock<Regex> = OnceLock::new();
    let ends = ENDS_TABLE.get_or_init(|| {
        [
            r"^\s{0,3}#{1,6}\s",
            r"^\s{0,3}([-*_])(\s*[-*_]){2,}\s*$",
            r"^\s{0,3}>",
            r"^\s*(?:[-*+]|(?-u:\d){1,3}[.)])\s+",
        ]
        .iter()
        .map(|source| Regex::new(source).unwrap())
        .collect()
    });
    let piped = re(&PIPED, r"^\s*\|.*\|\s*$");
    let mut flags = vec![false; lines.len()];
    let mut in_table = false;
    let mut fence: Option<Fence> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some(open) = &fence {
            if closes_fence(line, open) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = fence_opener(line, Some(usize::MAX)) {
            fence = Some(open);
            in_table = false;
            continue;
        }
        if line.trim().is_empty() || ends.iter().any(|pattern| pattern.is_match(line)) {
            in_table = false;
        }
        if in_table {
            flags[i] = true;
            continue;
        }
        let next = lines.get(i + 1);
        if line.contains('|')
            && next.is_some_and(|next| next.contains('|'))
            && next.is_some_and(|next| delimiter_row(next))
            && cell_texts(line).len() == cell_texts(next.unwrap()).len()
        {
            in_table = true;
            flags[i] = true;
        } else if piped.is_match(line) {
            flags[i] = true;
        }
    }
    flags
}

// ---- block parsing ----

const SENTENCE_END: &str = r#"[.!?…]["'”’)\]]*$"#;

pub fn lines_are_paragraphs(source: &str) -> bool {
    static END: OnceLock<Regex> = OnceLock::new();
    let text = source.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_end_matches('\n');
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() < 2 || lines.iter().any(|line| line.trim().is_empty()) {
        return false;
    }
    let mut lengths: Vec<usize> = lines
        .iter()
        .map(|line| line.trim().chars().count())
        .collect();
    lengths.sort_unstable();
    let ending = lines
        .iter()
        .filter(|line| re(&END, SENTENCE_END).is_match(line.trim_end()))
        .count();
    lengths[lengths.len() >> 1] >= 100 && ending as f64 / lines.len() as f64 >= 0.8
}

struct Current {
    kind: BlockType,
    line: usize,
    level: usize,
    bold_label: bool,
    raws: Vec<String>,
    lines: Vec<(usize, String)>,
}

pub fn parse_document(source: &str, line_paragraphs: bool) -> Vec<Block> {
    static FRONT_END: OnceLock<Regex> = OnceLock::new();
    static HEADING: OnceLock<Regex> = OnceLock::new();
    static THEMATIC: OnceLock<Regex> = OnceLock::new();
    static LIST: OnceLock<Regex> = OnceLock::new();
    static QUOTE: OnceLock<Regex> = OnceLock::new();
    static TEMPLATE: OnceLock<Regex> = OnceLock::new();
    static LINK_DEF: OnceLock<Regex> = OnceLock::new();
    static IGNORE_OFF: OnceLock<Regex> = OnceLock::new();
    static IGNORE_ON: OnceLock<Regex> = OnceLock::new();
    static BOLD_LABEL: OnceLock<Regex> = OnceLock::new();
    static HTML_OPEN: OnceLock<Regex> = OnceLock::new();
    static HTML_ONE: OnceLock<Regex> = OnceLock::new();
    static BOLD_COUNT: OnceLock<Regex> = OnceLock::new();

    let front_end = re(&FRONT_END, r"^(---|\.\.\.)\s*$");
    let heading_re = re(&HEADING, r"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$");
    let thematic = re(
        &THEMATIC,
        r"^\s{0,3}(-)(\s*-){2,}\s*$|^\s{0,3}(\*)(\s*\*){2,}\s*$|^\s{0,3}(_)(\s*_){2,}\s*$",
    );
    let list_re = re(&LIST, r"^(\s*)([-*+]|(?-u:\d){1,3}[.)])\s+(.*)$");
    let quote_re = re(&QUOTE, r"^\s{0,3}>\s?(.*)$");
    let template = re(
        &TEMPLATE,
        r#"^\s*(\{%.*%\}|\{\{[#/].*\}\}|import[ \t]+(?:[A-Za-z0-9_*${},\t ]+[ \t]from[ \t]+)?['"]|export[ \t]+(?:default(?-u:\b)|const(?-u:\b)|let(?-u:\b)|var(?-u:\b)|function(?-u:\b)|async(?-u:\b)|class(?-u:\b)|[{*]))"#,
    );
    let link_def = re(
        &LINK_DEF,
        r#"^\s{0,3}\[[^\^\]\n][^\]\n]*\]:\s*\S+(?:\s+(?:"[^"]*"|'[^']*'|\([^)]*\)))?\s*$"#,
    );
    let ignore_off = re(&IGNORE_OFF, r"<!--\s*unslop:off\s*-->");
    let ignore_on = re(&IGNORE_ON, r"<!--\s*unslop:on\s*-->");
    let bold_label_re = re(
        &BOLD_LABEL,
        r"^\s*(?:\*\*|__)[^*_\n]{1,60}?(?:[:\u{2013}\u{2014}]\s*(?:\*\*|__)|(?:\*\*|__)\s*[:\u{2013}\u{2014}-])",
    );
    let html_open = re(&HTML_OPEN, r"^\s*<!--");
    let html_one = re(&HTML_ONE, r"^\s*<!--.*-->\s*$");
    let bold_count_re = re(&BOLD_COUNT, r"\*\*[^*\n]+\*\*|__[^_\n]+__");

    let normalised = source.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<String> = normalised.split('\n').map(str::to_owned).collect();
    let table_rows = table_row_flags(&raw_lines);
    let has_front = raw_lines.first().is_some_and(|line| line.trim() == "---")
        && raw_lines
            .iter()
            .skip(1)
            .any(|line| front_end.is_match(line));

    let mut blocks: Vec<Block> = Vec::new();
    let mut current: Option<Current> = None;
    let mut fence: Option<Fence> = None;
    let mut ignored = false;
    let mut in_front = false;
    let mut in_comment = false;
    let mut in_indented_code = false;
    let mut previous_blank = true;
    let mut items: Vec<usize> = Vec::new();

    fn close_items_above(items: &mut Vec<usize>, indent: usize) {
        while items.last().is_some_and(|last| *last > indent) {
            items.pop();
        }
    }

    fn flush(current: &mut Option<Current>, blocks: &mut Vec<Block>, bold_count_re: &Regex) {
        let Some(block) = current.take() else {
            return;
        };
        blocks.push(finish_block(block, bold_count_re));
    }

    for (i, line) in raw_lines.iter().enumerate() {
        let no = i + 1;
        if i == 0 && has_front {
            in_front = true;
            continue;
        }
        if in_front {
            if front_end.is_match(line) {
                in_front = false;
            }
            continue;
        }
        if let Some(open) = fence.clone() {
            if open.quoted && quote_prefix(line).is_none() {
                fence = None;
            } else {
                if closes_fence(line, &open) {
                    fence = None;
                }
                continue;
            }
        }
        if ignore_off.is_match(line) {
            flush(&mut current, &mut blocks, bold_count_re);
            ignored = true;
            continue;
        }
        if ignore_on.is_match(line) {
            ignored = false;
            continue;
        }
        if ignored {
            continue;
        }
        if let Some(open) = fence_opener(line, items.last().copied()) {
            flush(&mut current, &mut blocks, bold_count_re);
            if !open.quoted {
                close_items_above(&mut items, indent_width(line));
            }
            fence = Some(open);
            continue;
        }
        if in_comment {
            if line.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if html_open.is_match(line) && !line.contains("-->") {
            flush(&mut current, &mut blocks, bold_count_re);
            in_comment = true;
            continue;
        }
        if html_one.is_match(line) || template.is_match(line) {
            flush(&mut current, &mut blocks, bold_count_re);
            continue;
        }
        if current.is_none() && link_def.is_match(line) {
            continue;
        }
        if line.trim().is_empty() {
            flush(&mut current, &mut blocks, bold_count_re);
            previous_blank = true;
            continue;
        }
        let was_blank = previous_blank;
        previous_blank = false;
        let lead = indent_width(line);
        if was_blank {
            close_items_above(&mut items, lead);
        }
        let continues_code = in_indented_code;
        let starts_code = was_blank || continues_code;
        in_indented_code = starts_code
            && lead >= (items.last().copied().unwrap_or(0) + 4)
            && (continues_code || !list_re.is_match(line));
        if in_indented_code {
            continue;
        }
        if let Some(caps) = heading_re.captures(line) {
            flush(&mut current, &mut blocks, bold_count_re);
            items.clear();
            let text = caps.get(2).map_or("", |m| m.as_str()).to_owned();
            let level = caps.get(1).unwrap().as_str().len();
            current = Some(Current {
                kind: BlockType::Heading,
                line: no,
                level,
                bold_label: false,
                raws: vec![text.clone()],
                lines: vec![(no, clean_inline(&text).trim().to_owned())],
            });
            flush(&mut current, &mut blocks, bold_count_re);
            continue;
        }
        if thematic.is_match(line) {
            flush(&mut current, &mut blocks, bold_count_re);
            items.clear();
            continue;
        }
        if table_rows[i] {
            flush(&mut current, &mut blocks, bold_count_re);
            if !delimiter_row(line) {
                let raw = line
                    .trim()
                    .trim_start_matches('|')
                    .trim_end_matches('|')
                    .replace('|', " · ");
                current = Some(Current {
                    kind: BlockType::TableRow,
                    line: no,
                    level: 0,
                    bold_label: false,
                    raws: vec![raw.clone()],
                    lines: vec![(no, clean_inline(&raw).trim().to_owned())],
                });
            }
            flush(&mut current, &mut blocks, bold_count_re);
            continue;
        }
        if let Some(caps) = list_re.captures(line) {
            flush(&mut current, &mut blocks, bold_count_re);
            let indent = caps.get(1).unwrap().as_str();
            let marker = caps.get(2).unwrap().as_str();
            let content = caps.get(3).unwrap().as_str().to_owned();
            let marker_end = indent.chars().count() + marker.chars().count();
            let gap = line.chars().count() as isize
                - content.chars().count() as isize
                - marker_end as isize;
            close_items_above(&mut items, indent.chars().count());
            items.push(marker_end + if gap > 4 { 1 } else { gap.max(0) as usize });
            let bold_label = bold_label_re.is_match(&content);
            current = Some(Current {
                kind: BlockType::ListItem,
                line: no,
                level: 0,
                bold_label,
                raws: vec![content.clone()],
                lines: vec![(no, clean_inline(&content).trim().to_owned())],
            });
            continue;
        }
        if let Some(caps) = quote_re.captures(line) {
            let content = caps.get(1).map_or("", |m| m.as_str()).to_owned();
            if current
                .as_ref()
                .is_none_or(|current| current.kind != BlockType::Quote)
            {
                flush(&mut current, &mut blocks, bold_count_re);
                current = Some(Current {
                    kind: BlockType::Quote,
                    line: no,
                    level: 0,
                    bold_label: false,
                    raws: vec![content.clone()],
                    lines: vec![(no, clean_inline(&content).trim().to_owned())],
                });
            } else if let Some(current) = current.as_mut() {
                current.raws.push(content.clone());
                current
                    .lines
                    .push((no, clean_inline(&content).trim().to_owned()));
            }
            continue;
        }
        if current.is_some()
            && !(line_paragraphs && current.as_ref().unwrap().kind == BlockType::Paragraph)
        {
            let trimmed = line.trim().to_owned();
            if let Some(current) = current.as_mut() {
                current.raws.push(trimmed.clone());
                current
                    .lines
                    .push((no, clean_inline(&trimmed).trim().to_owned()));
            }
        } else {
            flush(&mut current, &mut blocks, bold_count_re);
            close_items_above(&mut items, lead);
            let trimmed = line.trim().to_owned();
            current = Some(Current {
                kind: BlockType::Paragraph,
                line: no,
                level: 0,
                bold_label: false,
                raws: vec![trimmed.clone()],
                lines: vec![(no, clean_inline(&trimmed).trim().to_owned())],
            });
        }
    }
    flush(&mut current, &mut blocks, bold_count_re);
    blocks
}

fn block_text(block: &Current) -> (String, Locate) {
    let by_line = block
        .lines
        .iter()
        .map(|(_, text)| text.clone())
        .collect::<Vec<_>>()
        .join(" ");
    let starts: Vec<(usize, usize)> = {
        let mut offset = 0usize;
        let mut starts = Vec::new();
        for (no, text) in &block.lines {
            starts.push((offset, *no));
            offset += text.len() + 1;
        }
        starts
    };
    let locate = Locate::Lines(starts.clone());
    if block.raws.len() == 1 {
        return (by_line, locate);
    }
    let whole = clean_inline(&block.raws.join(" ")).trim().to_owned();
    let squash = |text: &str| {
        let mut out = String::with_capacity(text.len());
        let mut space = false;
        for c in text.chars() {
            if c.is_whitespace() {
                if !space {
                    out.push(' ');
                    space = true;
                }
            } else {
                out.push(c);
                space = false;
            }
        }
        out
    };
    if squash(&whole) == squash(&by_line) {
        return (by_line, locate);
    }
    let ratio = by_line.len() as f64 / whole.len().max(1) as f64;
    (whole, Locate::Ratio(starts, ratio))
}

/// Replaces every HTML comment with `replacement`, as `markdown.mjs` does.
pub(crate) fn remove_comments(text: &str, replacement: &str) -> String {
    let mut out = String::new();
    let mut position = 0usize;
    loop {
        let Some(open) = text[position..].find("<!--").map(|at| at + position) else {
            out.push_str(&text[position..]);
            return out;
        };
        let Some(close) = text[open + 4..].find("-->").map(|at| at + open + 4) else {
            out.push_str(&text[position..]);
            return out;
        };
        out.push_str(&text[position..open]);
        out.push_str(replacement);
        position = close + 3;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RegionKind {
    Fence,
    Indented,
    Ignored,
}

pub(crate) struct Region {
    pub kind: RegionKind,
    pub start: usize,
    pub end: usize,
}

/// The lines that are not prose, as 1-based inclusive ranges, matching `blocks.mjs`.
pub(crate) fn regions(source: &str) -> Vec<Region> {
    static FRONT_END: OnceLock<Regex> = OnceLock::new();
    static LIST_ITEM: OnceLock<Regex> = OnceLock::new();
    static IGNORE_OFF: OnceLock<Regex> = OnceLock::new();
    static IGNORE_ON: OnceLock<Regex> = OnceLock::new();
    let front_end = re(&FRONT_END, r"^(---|\.\.\.)\s*$");
    let list_item = re(&LIST_ITEM, r"^(\s*)([-*+]|(?-u:\d){1,3}[.)])\s+(.*)$");
    let ignore_off = re(&IGNORE_OFF, r"<!--\s*unslop:off\s*-->");
    let ignore_on = re(&IGNORE_ON, r"<!--\s*unslop:on\s*-->");

    let normalised = source.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalised.split('\n').collect();
    let has_front = lines.first().is_some_and(|line| line.trim() == "---")
        && lines.iter().skip(1).any(|line| front_end.is_match(line));
    let mut found: Vec<Region> = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut ignored: Option<usize> = None;
    let mut in_front = false;
    let mut in_indented = false;
    let mut previous_blank = true;
    let mut items: Vec<usize> = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        let no = index + 1;
        if index == 0 && has_front {
            in_front = true;
            continue;
        }
        if in_front {
            if front_end.is_match(line) {
                in_front = false;
            }
            continue;
        }
        if let Some(open) = fence.clone() {
            if open.quoted && quote_prefix(line).is_none() {
                fence = None;
            } else {
                if let Some(last) = found.last_mut() {
                    last.end = no;
                }
                if closes_fence(line, &open) {
                    fence = None;
                }
                continue;
            }
        }
        if ignore_off.is_match(line) {
            let at = match ignored {
                Some(at) => at,
                None => {
                    found.push(Region {
                        kind: RegionKind::Ignored,
                        start: no,
                        end: no,
                    });
                    found.len() - 1
                }
            };
            found[at].end = no;
            ignored = Some(at);
            continue;
        }
        if ignore_on.is_match(line) {
            if let Some(at) = ignored {
                found[at].end = no;
            }
            ignored = None;
            continue;
        }
        if let Some(at) = ignored {
            found[at].end = no;
            continue;
        }
        if let Some(open) = fence_opener(line, items.last().copied()) {
            if !open.quoted {
                let indent = indent_width(line);
                while items.last().is_some_and(|last| *last > indent) {
                    items.pop();
                }
            }
            found.push(Region {
                kind: RegionKind::Fence,
                start: no,
                end: no,
            });
            fence = Some(open);
            continue;
        }
        if line.trim().is_empty() {
            previous_blank = true;
            continue;
        }
        let was_blank = previous_blank;
        previous_blank = false;
        let lead = indent_width(line);
        if was_blank {
            while items.last().is_some_and(|last| *last > lead) {
                items.pop();
            }
        }
        let continues = in_indented;
        let starts = was_blank || continues;
        in_indented = starts
            && lead >= (items.last().copied().unwrap_or(0) + 4)
            && (continues || !list_item.is_match(line));
        if in_indented {
            match found.last_mut() {
                Some(last) if last.kind == RegionKind::Indented && last.end + 1 == no => {
                    last.end = no;
                }
                _ => found.push(Region {
                    kind: RegionKind::Indented,
                    start: no,
                    end: no,
                }),
            }
            continue;
        }
        if let Some(caps) = list_item.captures(line) {
            let indent = caps.get(1).unwrap().as_str();
            let marker = caps.get(2).unwrap().as_str();
            let content = caps.get(3).unwrap().as_str();
            let marker_end = indent.chars().count() + marker.chars().count();
            let gap = line.chars().count() as isize
                - content.chars().count() as isize
                - marker_end as isize;
            while items
                .last()
                .is_some_and(|last| *last > indent.chars().count())
            {
                items.pop();
            }
            items.push(marker_end + if gap > 4 { 1 } else { gap.max(0) as usize });
        }
    }
    found
}

fn finish_block(block: Current, bold_count_re: &Regex) -> Block {
    let raw = block.raws.join("\n");
    let (text, locate) = block_text(&block);
    let has_code = text.contains("CODE");
    let sentences = if block.kind == BlockType::Heading {
        vec![text.clone()]
    } else {
        split_sentences(&text)
    };
    let bold_count = bold_count_re.find_iter(&raw).count();
    let mut finished = Block {
        kind: block.kind,
        line: block.line,
        level: block.level,
        bold_label: block.bold_label,
        raw,
        text,
        bold_count,
        spans: Vec::new(),
        locate,
        key: None,
        has_code,
    };
    finished = with_spans(finished, &sentences);
    finished
}

#[cfg(test)]
mod tests {
    use super::{mask_placeholders, table_row_flags};

    #[test]
    fn mask_placeholders_masks_string_tokens_and_strips_markup() {
        assert_eq!(mask_placeholders("Hi %(name)s"), "Hi X");
        assert_eq!(mask_placeholders("Hi [[x]]"), "Hi X");
        assert_eq!(mask_placeholders("Hi §a"), "Hi");
        assert_eq!(mask_placeholders("Hi |cFFFFFFFF"), "Hi");
    }

    #[test]
    fn an_indented_fence_hides_pipe_rows_from_tables() {
        let lines: Vec<String> = ["    ```", "    | a | b |", "    ```"]
            .iter()
            .map(|line| (*line).to_owned())
            .collect();
        assert_eq!(table_row_flags(&lines), [false, false, false]);
    }

    #[test]
    fn icu_branches_must_start_at_the_selector_position() {
        let groups = super::groups_of("{n, plural, one {x} {y}}");
        let icu = groups[0].icu.as_ref().unwrap();
        assert_eq!(icu.branches, [("one".to_owned(), "x".to_owned())]);
        let groups = super::groups_of("{n, plural, {x} one {y}}");
        assert!(groups[0].icu.as_ref().unwrap().branches.is_empty());
    }

    #[test]
    fn cells_strip_only_one_edge_pipe() {
        assert_eq!(super::cell_texts("|| a | b |"), ["", " a ", " b "]);
        assert_eq!(super::cell_texts("| a | b |"), [" a ", " b "]);
    }
}
