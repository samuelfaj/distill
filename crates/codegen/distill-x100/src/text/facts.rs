// Modified for Distill by Samuel Fajreldines, 2026.
//! The facts of a text: numbers, names, code, links, placeholders and tone
//! (upstream `lib/facts.mjs`). The scanners are hand-written where the JS uses
//! lookbehind or backreferences, which the `regex` crate does not have.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

use super::markdown::{
    RegionKind, code_span_texts, code_spans, groups_of, regions, remove_comments, unwrap_links,
    visible_text,
};
use super::text::{count_words, is_latin_script, split_sentences};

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

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

// ---- protected regions ----

pub(crate) struct Protected {
    pub front_matter: String,
    pub fences: Vec<String>,
    pub ignored: Vec<String>,
    pub prose: String,
}

fn strip_front_matter(source: &str) -> (String, String) {
    static FRONT_END: OnceLock<Regex> = OnceLock::new();
    let front_end = regex(&FRONT_END, r"^(---|\.\.\.)\s*$");
    let lines: Vec<&str> = source.split('\n').collect();
    if lines.first().map(|line| line.trim()) != Some("---") {
        return (String::new(), source.to_owned());
    }
    let Some(end) = lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > 0 && front_end.is_match(line))
        .map(|(index, _)| index)
    else {
        return (String::new(), source.to_owned());
    };
    (lines[..=end].join("\n"), lines[end + 1..].join("\n"))
}

pub(crate) fn protected_regions(source: &str) -> Protected {
    let text = source.replace("\r\n", "\n").replace('\r', "\n");
    let (front_matter, body) = strip_front_matter(&text);
    let lines: Vec<&str> = body.split('\n').collect();
    let mut covered = vec![false; lines.len()];
    let mut fences = Vec::new();
    let mut ignored = Vec::new();
    for region in regions(&body) {
        let slice = lines[region.start - 1..region.end].join("\n");
        match region.kind {
            RegionKind::Ignored => ignored.push(slice),
            _ => fences.push(slice),
        }
        for cover in covered.iter_mut().take(region.end).skip(region.start - 1) {
            *cover = true;
        }
    }
    let prose = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| !covered[*index])
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n");
    Protected {
        front_matter,
        fences,
        ignored,
        prose,
    }
}

// ---- numbers ----

const NUMBER_WORDS: &[(&str, u64)] = &[
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
    ("ten", 10),
    ("eleven", 11),
    ("twelve", 12),
    ("twenty", 20),
    ("thirty", 30),
    ("forty", 40),
    ("fifty", 50),
    ("sixty", 60),
    ("hundred", 100),
    ("thousand", 1000),
    ("million", 1_000_000),
];

fn normalize_number(token: &str) -> String {
    let mut text: String = token.chars().filter(|c| *c != ',').collect();
    let currency_len = text
        .chars()
        .next()
        .filter(|c| matches!(c, '$' | '€' | '£'))
        .map_or(0, char::len_utf8);
    let rest = &text[currency_len..];
    let zeros = rest.chars().take_while(|c| *c == '0').count();
    if zeros > 0 && rest.chars().nth(zeros).is_some_and(|c| c.is_ascii_digit()) {
        text = format!("{}{}", &text[..currency_len], &rest[zeros..]);
    }
    let suffix_len = text
        .chars()
        .rev()
        .take_while(|c| matches!(c, '%' | 'x' | '×' | '+'))
        .map(char::len_utf8)
        .sum::<usize>();
    let split = text.len() - suffix_len;
    let (core, suffix) = text.split_at(split);
    let mut core = core.to_owned();
    if let Some(dot) = core.find('.') {
        let (whole, fraction) = core.split_at(dot + 1);
        let trimmed = fraction.trim_end_matches('0');
        core = format!("{whole}{trimmed}");
        if core.ends_with('.') {
            core.pop();
        }
    }
    format!("{core}{suffix}")
}

fn version_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(
        &RE,
        r"(?-u:\b)v?(?-u:\d)+(?:\.(?-u:\d)+){2,}[A-Za-z0-9_.-]*(?-u:\b)",
    )
}

fn number_word_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let words = NUMBER_WORDS
            .iter()
            .map(|(word, _)| *word)
            .collect::<Vec<_>>()
            .join("|");
        RegexBuilder::new(&format!(r"(?-u:\b)({words})(?-u:\b)"))
            .case_insensitive(true)
            .build()
            .unwrap()
    })
}

fn number_matches(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut found = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let (start, c) = chars[i];
        let previous = i.checked_sub(1).map(|k| chars[k].1);
        if previous.is_some_and(|p| is_word(p) || p == '.') {
            i += 1;
            continue;
        }
        let mut k = i;
        if matches!(c, '$' | '€' | '£') {
            k += 1;
        }
        if k >= chars.len() || !chars[k].1.is_ascii_digit() {
            i += 1;
            continue;
        }
        let first_digit = k;
        k += 1;
        while k < chars.len() && (chars[k].1.is_ascii_digit() || chars[k].1 == ',') {
            k += 1;
        }
        let run_end = k;
        let decimal_end =
            if k + 1 < chars.len() && chars[k].1 == '.' && chars[k + 1].1.is_ascii_digit() {
                let mut end = k + 2;
                while end < chars.len() && chars[end].1.is_ascii_digit() {
                    end += 1;
                }
                Some(end)
            } else {
                None
            };
        let is_suffix =
            |at: usize| matches!(chars.get(at).map(|(_, c)| *c), Some('%' | 'x' | '×' | '+'));
        let next_not_word = |at: usize| !chars.get(at).map(|(_, c)| *c).is_some_and(is_word);
        // The upstream regex backtracks from the longer match to a shorter one
        // when the trailing lookahead sees a word char, so do the same.
        let mut chosen = None;
        if let Some(decimal_end) = decimal_end {
            if is_suffix(decimal_end) && next_not_word(decimal_end + 1) {
                chosen = Some(decimal_end + 1);
            } else if next_not_word(decimal_end) {
                chosen = Some(decimal_end);
            }
        }
        if chosen.is_none() {
            if is_suffix(run_end) && next_not_word(run_end + 1) {
                chosen = Some(run_end + 1);
            } else if next_not_word(run_end) {
                chosen = Some(run_end);
            }
        }
        if chosen.is_none() {
            let mut base = run_end;
            while base > first_digit + 1 {
                base -= 1;
                if next_not_word(base) {
                    chosen = Some(base);
                    break;
                }
            }
        }
        if let Some(end) = chosen {
            let byte_end = chars.get(end).map_or(text.len(), |(b, _)| *b);
            found.push((start, byte_end));
            i = end;
        } else {
            i += 1;
        }
    }
    found
}

pub fn numbers_of(text: &str, words: bool) -> Vec<String> {
    static PERCENT: OnceLock<Regex> = OnceLock::new();
    let without_versions = version_regex().replace_all(text, " ");
    let percent = regex(&PERCENT, r"(?i)((?-u:\d))\s*(?:percent|per\s+cent)(?-u:\b)");
    let without_versions = percent.replace_all(&without_versions, "$1%").into_owned();
    let mut found = Vec::new();
    for (start, end) in number_matches(&without_versions) {
        let token = &without_versions[start..end];
        let normalized = normalize_number(token);
        let written_one = token.contains('.')
            || (token.starts_with('0') && token.chars().nth(1).is_some_and(|c| c.is_ascii_digit()));
        if normalized != "1" || written_one {
            found.push(normalized);
        }
    }
    if words {
        for caps in number_word_regex().captures_iter(&without_versions) {
            let word = caps[1].to_lowercase();
            if let Some((_, value)) = NUMBER_WORDS.iter().find(|(name, _)| *name == word) {
                found.push(value.to_string());
            }
        }
    }
    found.sort();
    found
}

// ---- placeholders ----

fn name_end(text: &str, start: usize) -> Option<usize> {
    let mut chars = text[start..].char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut end = start + first.len_utf8();
    for (offset, c) in chars {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            end = start + offset + c.len_utf8();
        } else {
            break;
        }
    }
    Some(end)
}

fn skip_digits(text: &str, mut at: usize) -> usize {
    while text[at..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
    {
        at += text[at..].chars().next().unwrap().len_utf8();
    }
    at
}

fn format_end(text: &str, mut at: usize) -> usize {
    while text[at..]
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '-' | '+' | '0' | '#'))
    {
        at += 1;
    }
    at = skip_digits(text, at);
    if text[at..].starts_with('.') {
        let after = skip_digits(text, at + 1);
        if after > at + 1 {
            at = after;
        }
    }
    at
}

fn printf_end(text: &str, start: usize) -> Option<usize> {
    if start > 0 && text[..start].ends_with('%') {
        return None;
    }
    if !text[start..].starts_with('%') {
        return None;
    }
    let mut at = start + 1;
    let digits = skip_digits(text, at);
    if digits > at && text[digits..].starts_with('$') {
        at = digits + 1;
    }
    at = format_end(text, at);
    let types = "sdifuxXeEgGcpn@";
    let lengths = "sdifuxXeEgGcpn";
    if let Some(c) = text[at..].chars().next()
        && types.contains(c)
    {
        return Some(at + c.len_utf8());
    }
    for length in ["hh", "h", "ll", "l", "L", "q", "j", "z", "t"] {
        if let Some(rest) = text[at..].strip_prefix(length)
            && let Some(c) = rest.chars().next()
            && lengths.contains(c)
        {
            let end = at + length.len() + c.len_utf8();
            if text[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            {
                return None;
            }
            return Some(end);
        }
    }
    None
}

fn python_named_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix("%(")?;
    let name = name_end(rest, 0)?;
    let after = &rest[name..];
    let after = after.strip_prefix(')')?;
    let at = start + 2 + name + 1;
    let at = format_end(text, at);
    let c = text[at..].chars().next()?;
    if "sdifuxXeEgGcr".contains(c) {
        let _ = after;
        Some(at + c.len_utf8())
    } else {
        None
    }
}

fn ruby_angle_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix("%<")?;
    let name = name_end(rest, 0)?;
    let after = &rest[name..];
    after.strip_prefix('>')?;
    let at = format_end(text, start + 2 + name + 1);
    let c = text[at..].chars().next()?;
    if "sdifuxXeEgGcpn".contains(c) {
        Some(at + c.len_utf8())
    } else {
        None
    }
}

fn ruby_brace_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix("%{")?;
    let name = name_end(rest, 0)?;
    rest[name..].strip_prefix('}')?;
    Some(start + 2 + name + 1)
}

fn js_template_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix("${")?;
    let close = rest.find('}')?;
    if rest[..close].contains('{') {
        return None;
    }
    Some(start + 2 + close + 1)
}

fn erb_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix("<%")?;
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    let mut at = 0usize;
    for (offset, c) in rest.char_indices() {
        if c == '%' || c == '>' {
            at = offset;
            break;
        }
    }
    if !rest[at..].starts_with("%>") {
        return None;
    }
    Some(start + text[start..].len() - rest.len() + at + 2)
}

fn wiki_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix("[[")?;
    let mut at = None;
    for (offset, c) in rest.char_indices() {
        if c == '[' || c == ']' {
            at = Some(offset);
            break;
        }
    }
    let at = at?;
    if !rest[at..].starts_with("]]") {
        return None;
    }
    Some(start + 2 + at + 2)
}

fn double_under_end(text: &str, start: usize) -> Option<usize> {
    if start > 0
        && text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let rest = text[start..].strip_prefix("__")?;
    let first = rest.chars().next()?;
    if !(first.is_ascii_alphanumeric() || first == '_') {
        return None;
    }
    let mut cursor = 0usize;
    let mut at = None;
    while let Some(close) = rest[cursor..].find("__").map(|offset| cursor + offset) {
        let body = &rest[cursor..close];
        if !body.is_empty()
            && body
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            at = Some(close + 2);
            cursor = close + 2;
            if rest[cursor..].starts_with(|c: char| c.is_alphanumeric()) {
                continue;
            }
            break;
        }
        cursor = close + 2;
    }
    let at = at?;
    let end = start + 2 + at;
    if text[end..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(end)
}

fn percent_named_end(text: &str, start: usize) -> Option<usize> {
    if start > 0
        && text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| is_word(c) || c == '%')
    {
        return None;
    }
    let rest = text[start..].strip_prefix('%')?;
    let first = rest.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut at = 0usize;
    for (offset, c) in rest.char_indices() {
        if c.is_ascii_alphanumeric() || c == '_' {
            at = offset + c.len_utf8();
        } else {
            break;
        }
    }
    if !rest[at..].starts_with('%') {
        return None;
    }
    let end = start + 1 + at + 1;
    if text[end..]
        .chars()
        .next()
        .is_some_and(|c| is_word(c) || c == '%')
    {
        return None;
    }
    Some(end)
}

fn percent_numbered_end(text: &str, start: usize) -> Option<usize> {
    if start > 0
        && text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| is_word(c) || c == '%')
    {
        return None;
    }
    let rest = text[start..].strip_prefix('%')?;
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if !(1..=2).contains(&digits) {
        return None;
    }
    let at = digits;
    let mut with_bang = None;
    if rest[at..].starts_with('!')
        && let Some(close) = rest[at + 1..].find('!')
    {
        let body = &rest[at + 1..at + 1 + close];
        if !body.chars().any(|c| c.is_whitespace()) {
            with_bang = Some(at + 1 + close + 1);
        }
    }
    // The trailing lookahead prefers the longest match, then the bare `%N`
    // form, as the upstream regex backtracks.
    for at in [with_bang, Some(digits)].into_iter().flatten() {
        let end = start + 1 + at;
        if !text[end..]
            .chars()
            .next()
            .is_some_and(|c| is_word(c) || c == '%' || c == '$')
        {
            return Some(end);
        }
    }
    None
}

fn dollar_named_end(text: &str, start: usize) -> Option<usize> {
    let rest = text[start..].strip_prefix('$')?;
    let first = rest.chars().next()?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    let mut at = first.len_utf8();
    for c in rest[at..].chars() {
        if c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' {
            at += c.len_utf8();
        } else {
            break;
        }
    }
    rest[at..].strip_prefix('$')?;
    Some(start + 1 + at + 1)
}

fn simple_regex_end(text: &str, start: usize, re: &Regex) -> Option<usize> {
    let m = re.find(&text[start..])?;
    if m.start() != 0 {
        return None;
    }
    Some(start + m.end())
}

struct Alternatives {
    plain: Vec<fn(&str, usize) -> Option<usize>>,
    strings: Vec<fn(&str, usize) -> Option<usize>>,
}

fn alternatives() -> &'static Alternatives {
    static ONCE: OnceLock<Alternatives> = OnceLock::new();
    ONCE.get_or_init(|| {
        static RPG_VAR: OnceLock<Regex> = OnceLock::new();
        static I18NEXT: OnceLock<Regex> = OnceLock::new();
        Alternatives {
            plain: vec![
                printf_end,
                python_named_end,
                ruby_angle_end,
                ruby_brace_end,
                js_template_end,
                erb_end,
                wiki_end,
            ],
            strings: vec![
                double_under_end,
                percent_named_end,
                percent_numbered_end,
                dollar_named_end,
                |text, start| {
                    simple_regex_end(text, start, regex(&RPG_VAR, r"\\[VNPvnp]\[(?-u:\d)+\]"))
                },
                |text, start| {
                    let rest = text[start..].strip_prefix("\\")?;
                    let c = rest.chars().next()?;
                    if !matches!(c, 'G' | 'g') {
                        return None;
                    }
                    if rest[c.len_utf8()..]
                        .chars()
                        .next()
                        .is_some_and(|next| next.is_ascii_alphabetic())
                    {
                        return None;
                    }
                    Some(start + 2)
                },
                |text, start| simple_regex_end(text, start, regex(&I18NEXT, r"\$t\([^()\n]*\)")),
            ],
        }
    })
}

/// Every placeholder mention, left to right, in the order a global regex would find them.
pub(crate) fn placeholder_matches(text: &str, strings: bool) -> Vec<(usize, usize)> {
    let table = alternatives();
    let mut found = Vec::new();
    let mut at = 0usize;
    while at < text.len() {
        let mut end = None;
        for matcher in &table.plain {
            if let Some(found_end) = matcher(text, at) {
                end = Some(found_end);
                break;
            }
        }
        if end.is_none() && strings {
            for matcher in &table.strings {
                if let Some(found_end) = matcher(text, at) {
                    end = Some(found_end);
                    break;
                }
            }
        }
        if let Some(end) = end {
            found.push((at, end));
            at = end;
        } else {
            at += text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    found
}

pub(crate) fn replace_matches(text: &str, matches: &[(usize, usize)], replacement: &str) -> String {
    if matches.is_empty() {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut cursor = 0usize;
    for (start, end) in matches {
        out.push_str(&text[cursor..*start]);
        out.push_str(replacement);
        cursor = *end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn one_line(token: &str) -> String {
    token.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn placeholders_of(text: &str, strings: bool) -> Vec<String> {
    let matches = placeholder_matches(text, strings);
    let cleaned = replace_matches(text, &matches, " ");
    let mut tokens = Vec::new();
    for group in groups_of(&cleaned) {
        match group.icu {
            None => tokens.push(format!("{{{}}}", one_line(group.inner.trim()))),
            Some(icu) => {
                tokens.push(format!("{{{},{}}}", icu.name, icu.kind));
                for (selector, body) in &icu.branches {
                    tokens.push(format!("{},{}:{}", icu.name, icu.kind, selector));
                    let _ = body;
                }
            }
        }
    }
    for (start, end) in matches {
        tokens.push(one_line(&text[start..end]));
    }
    tokens.sort();
    tokens
}

fn replace_icu_tokens(text: &str) -> String {
    // ICU groups are handled by `visible_text`; empty groups remain plain text.
    text.to_owned()
}

pub fn strip_placeholders(text: &str, strings: bool) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static CDATA: OnceLock<Regex> = OnceLock::new();
    static STRING_MARKUP: OnceLock<Regex> = OnceLock::new();
    static BRACKET: OnceLock<Regex> = OnceLock::new();
    let matches = placeholder_matches(text, strings);
    let masked = replace_matches(text, &matches, " ");
    let stripped = visible_text(&replace_icu_tokens(&masked), " ", true);
    let stripped = regex(&TAG, r"</?[A-Za-z][^<>]*>").replace_all(&stripped, " ");
    if !strings {
        return stripped.into_owned();
    }
    let stripped = regex(&CDATA, r"<!\[CDATA\[|\]\]>").replace_all(&stripped, " ");
    let stripped = regex(&STRING_MARKUP, string_markup_source()).replace_all(&stripped, " ");
    regex(&BRACKET, bracket_markup_source())
        .replace_all(&stripped, " ")
        .into_owned()
}

pub(crate) fn string_markup_source() -> &'static str {
    r"§[0-9A-Za-z!]|\|c[0-9A-Fa-f]{8}|\|[rnh]|\|H[^|\n]*\|h|\|T[^|\n]*\|t|\\[CIci]\[(?-u:\d)+\]|\\[.|!^<>{}$]"
}

pub(crate) fn bracket_markup_source() -> &'static str {
    r"\[(?:\/?[A-Za-z][A-Za-z0-9_.!-]*(?:[= ][^\[\]\n]*)?|#[0-9A-Fa-f]{3,8})?\]"
}

pub fn tags_of(text: &str, strings: bool) -> Vec<String> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static CDATA: OnceLock<Regex> = OnceLock::new();
    static STRING_MARKUP: OnceLock<Regex> = OnceLock::new();
    static BRACKET: OnceLock<Regex> = OnceLock::new();
    static PIPE: OnceLock<Regex> = OnceLock::new();
    static SPACE: OnceLock<Regex> = OnceLock::new();
    let pipe = regex(&PIPE, r" ?\| ?");
    let space = regex(&SPACE, r"\s+");
    let normalize = |tag: &str| {
        pipe.replace_all(&space.replace_all(tag, " "), "|")
            .into_owned()
    };
    let mut found: Vec<String> = regex(&TAG, r"</?[A-Za-z][^<>]*>")
        .find_iter(text)
        .map(|m| normalize(m.as_str()))
        .collect();
    if strings {
        let rest = regex(&TAG, r"</?[A-Za-z][^<>]*>").replace_all(text, " ");
        let rest = regex(&CDATA, r"<!\[CDATA\[|\]\]>").replace_all(&rest, " ");
        found.extend(
            regex(&STRING_MARKUP, string_markup_source())
                .find_iter(&rest)
                .map(|m| normalize(m.as_str())),
        );
        let rest = regex(&STRING_MARKUP, string_markup_source()).replace_all(&rest, " ");
        found.extend(
            regex(&BRACKET, bracket_markup_source())
                .find_iter(&rest)
                .map(|m| normalize(m.as_str())),
        );
    }
    found.sort();
    found
}

// ---- identifiers ----

fn identifier_regexes() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"(?-u:\b)[A-Za-z0-9_-]{0,100}_[A-Za-z0-9_-]{0,100}(?-u:\b)",
            r"(?-u:\b)[A-Za-z0-9_-]{1,100}(?:\.[A-Za-z][A-Za-z0-9_-]{0,100})+(?-u:\b)",
            r"(?-u:\b)[A-Za-z0-9_.-]{1,100}@[A-Za-z0-9_-]{1,100}(?:\.[A-Za-z0-9_-]{1,100})+(?-u:\b)",
            r"(?-u:\b)[A-Za-z0-9_.-]{0,100}/[A-Za-z0-9_./-]{0,100}[._][A-Za-z0-9_./-]{0,100}(?-u:\b)",
            r"(?-u:\b)[A-Za-z0-9_-]{0,100}[a-z][A-Z][A-Za-z0-9_-]{0,100}(?-u:\b)",
            r"(?-u:\b)[A-Z]{2,}-(?-u:\d)+(?-u:\b)",
            r"#[0-9A-Fa-f]{3,8}(?-u:\b)",
            r"(?-u:\b)[A-Z](?-u:\d)+[A-Za-z0-9]*(?-u:\b)",
        ]
        .iter()
        .map(|source| {
            RegexBuilder::new(source)
                .size_limit(32 << 20)
                .build()
                .unwrap()
        })
        .collect()
    })
}

fn trim_trailing_punctuation(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let mut end = chars.len();
    while end > 0 && matches!(chars[end - 1], '.' | ',' | ';' | ':') {
        end -= 1;
    }
    if end < chars.len() {
        let before = if end == 0 { None } else { Some(chars[end - 1]) };
        if !before.is_some_and(|c| matches!(c, '.' | ',' | ';' | ':')) {
            return chars[..end].iter().collect();
        }
    }
    token.to_owned()
}

fn abbreviation(token: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    insensitive(&RE, r"^(?:e\.g|i\.e|a\.m|p\.m|u\.s|u\.k|ph\.d|vs|etc)$").is_match(token)
}

pub fn identifiers_of(text: &str, strings: bool) -> Vec<String> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static BRACES: OnceLock<Regex> = OnceLock::new();
    static STRING_MARKUP: OnceLock<Regex> = OnceLock::new();
    let matches = placeholder_matches(text, strings);
    let without_tokens = replace_matches(text, &matches, " ");
    let without_tokens = regex(&BRACES, r"\{[^{}]*\}").replace_all(&without_tokens, " ");
    let without_tokens = regex(&TAG, r"</?[A-Za-z][^<>]*>").replace_all(&without_tokens, " ");
    let mut seen: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let push = |token: String, seen: &mut Vec<String>, known: &mut HashSet<String>| {
        if known.insert(token.clone()) {
            seen.push(token);
        }
    };
    if strings {
        for re in identifier_regexes() {
            for m in re.find_iter(&without_tokens) {
                push(trim_trailing_punctuation(m.as_str()), &mut seen, &mut known);
            }
        }
        let rest = regex(&STRING_MARKUP, string_markup_source()).replace_all(&without_tokens, " ");
        for re in identifier_regexes() {
            for m in re.find_iter(&rest) {
                push(trim_trailing_punctuation(m.as_str()), &mut seen, &mut known);
            }
        }
    } else {
        for re in identifier_regexes() {
            for m in re.find_iter(&without_tokens) {
                push(trim_trailing_punctuation(m.as_str()), &mut seen, &mut known);
            }
        }
    }
    for m in version_regex().find_iter(&without_tokens) {
        push(m.as_str().to_owned(), &mut seen, &mut known);
    }
    let mut found: Vec<String> = seen
        .into_iter()
        .filter(|token| {
            !Regex::new(r"^(?-u:\d)+(?:\.(?-u:\d)+)?$")
                .unwrap()
                .is_match(token)
                && !abbreviation(token)
        })
        .collect();
    found.sort();
    found
}

// ---- names, acronyms, quotes ----

const TITLE_SMALL: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "from", "if", "in", "into", "nor", "of",
    "on", "or", "the", "to", "up", "via", "with",
];

fn looks_title_cased(text: &str, min_words: usize) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = regex(&WORD, r"\p{L}[^\s]*");
    let words: Vec<&str> = word
        .find_iter(text)
        .map(|m| m.as_str())
        .filter(|word| !TITLE_SMALL.contains(&word.to_lowercase().as_str()))
        .collect();
    if words.len() < min_words {
        return false;
    }
    let capitals = words
        .iter()
        .filter(|word| word.chars().next().is_some_and(char::is_uppercase))
        .count();
    capitals as f64 / words.len() as f64 >= 0.8
}

fn prose_parts(line: &str) -> Vec<String> {
    static LIST: OnceLock<Regex> = OnceLock::new();
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let list = regex(&LIST, r"^\s*(?:[•◦▪▸►‣⁃·*+-]|(?-u:\d){1,3}[.)])\s+");
    let label = regex(&LABEL, r":\s|\s[–—-]\s");
    let trimmed = list.replace(line, "");
    let parts: Vec<String> = label.split(&trimmed).map(str::to_owned).collect();
    let last = parts.len().saturating_sub(1);
    parts
        .into_iter()
        .enumerate()
        .filter(|(index, part)| !looks_title_cased(part, if *index < last { 2 } else { 3 }))
        .map(|(_, part)| part)
        .collect()
}

fn is_name_word(word: &str) -> bool {
    let base = word
        .strip_suffix("'s")
        .or_else(|| word.strip_suffix("’s"))
        .unwrap_or(word);
    let mut chars = base.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_uppercase() {
        return false;
    }
    let mut rest = chars.peekable();
    if rest.next().is_none() {
        return false;
    }
    rest.all(|c| c.is_lowercase())
}

pub fn entities_of(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    for line in text.split('\n') {
        for part in prose_parts(line) {
            for sentence in split_sentences(&part) {
                let words: Vec<&str> = sentence.split_whitespace().collect();
                for word in words.iter().skip(1) {
                    let trimmed = trim_name_word(word);
                    if trimmed != "I" && is_name_word(&trimmed) {
                        let base = trimmed
                            .strip_suffix("'s")
                            .or_else(|| trimmed.strip_suffix("’s"))
                            .unwrap_or(&trimmed);
                        if known.insert(base.to_owned()) {
                            found.push(base.to_owned());
                        }
                    }
                }
            }
        }
    }
    found.sort();
    found
}

fn trim_name_word(word: &str) -> String {
    word.trim_start_matches(['(', '"', '\'', '“', '‘', '['])
        .trim_end_matches([')', '"', '\'', '”', '’', ']', '.', ',', ';', ':', '!', '?'])
        .to_owned()
}

fn shouted(line: &str) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let words: Vec<&str> = regex(&WORD, r"\p{L}[\p{L}'’-]*")
        .find_iter(line)
        .map(|m| m.as_str())
        .collect();
    words.len() >= 2
        && words
            .iter()
            .all(|word| *word == word.to_uppercase().as_str())
}

pub fn acronyms_of(raw: &str) -> Vec<String> {
    static UPPER: OnceLock<Regex> = OnceLock::new();
    let text = raw
        .split('\n')
        .filter(|line| !shouted(line))
        .collect::<Vec<_>>()
        .join("\n");
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|word| !word.is_empty())
        .collect();
    let upper = words.iter().filter(|word| is_acronym_word(word)).count();
    if words.len() >= 12 && upper as f64 / words.len() as f64 > 0.4 {
        return Vec::new();
    }
    let upper_re = regex(&UPPER, r"[A-Z]{2}[A-Z0-9]*");
    let mut found: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for m in upper_re.find_iter(&text) {
        let before = text[..m.start()].chars().next_back();
        let after = text[m.end()..].chars().next();
        if before.is_some_and(is_word) || after.is_some_and(is_word) {
            continue;
        }
        let _ = &chars;
        if known.insert(m.as_str().to_owned()) {
            found.push(m.as_str().to_owned());
        }
    }
    found.sort();
    found
}

fn is_acronym_word(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['.', ',', ';', ':', '!', '?']);
    let chars: Vec<char> = trimmed.chars().collect();
    chars.len() >= 2
        && chars[0].is_ascii_uppercase()
        && chars[1].is_ascii_uppercase()
        && chars
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub fn quotes_of(text: &str) -> Vec<String> {
    static QUOTE: OnceLock<Regex> = OnceLock::new();
    regex(&QUOTE, r#"["“]([^"”\n]{12,})["”]"#)
        .captures_iter(text)
        .filter_map(|caps| {
            let inner = caps.get(1)?.as_str();
            (count_words(inner) >= 3).then(|| inner.trim().to_owned())
        })
        .collect()
}

// ---- tone ----

pub(crate) struct Tone {
    pub absolutes: usize,
    pub examples: usize,
    pub explainers: usize,
    pub negated: Vec<String>,
    pub hedge_words: Vec<String>,
    pub conditions: Vec<String>,
    pub modal_hedges: usize,
    pub possibility: usize,
}

fn count_re(text: &str, re: &Regex) -> usize {
    re.find_iter(text).count()
}

fn negation_targets(text: &str) -> Vec<String> {
    static TARGET: OnceLock<Regex> = OnceLock::new();
    let target = regex(
        &TARGET,
        r#"(?i)(?-u:\b)(?:(?:not|no|never|cannot|without|neither|nor|(?-u:\w)+n['’]t)\s+((?:\(?(?:a|an|the|that|this|to|be|been|just|only|yet|always|ever|really|need|want|even|any|your|our|their|its|in|on|at|of|for|with|from|by|about|into|than)\)?\s+){0,3})|(?:unable|fail(?:s|ed|ing)?|refus(?:e|es|ed|ing))\s+to\s+(?:be\s+)?)\(?([\p{L}\p{N}][\p{L}\p{N}'’-]*)"#,
    );
    const FILLER: &[&str] = &[
        "a", "an", "the", "to", "be", "been", "just", "only", "yet", "always", "ever", "really",
        "even", "any", "your", "our", "their", "its", "is", "are", "was", "were", "it", "this",
        "that", "in", "on", "of", "for", "and", "or", "but", "with", "if", "you", "we", "they",
        "i",
    ];
    static NEED: OnceLock<Regex> = OnceLock::new();
    let need = regex(&NEED, r"(?i)(?-u:\b)(need|want)(?-u:\b)");
    let mut targets = Vec::new();
    for caps in target.captures_iter(text) {
        let word = caps[2].to_lowercase();
        let word = word
            .strip_suffix("'s")
            .or_else(|| word.strip_suffix("’s"))
            .unwrap_or(&word)
            .to_owned();
        if !FILLER.contains(&word.as_str()) {
            targets.push(word);
            continue;
        }
        if let Some(leads) = caps.get(1)
            && let Some(verb) = need.captures(leads.as_str())
        {
            targets.push(verb[1].to_lowercase());
        }
    }
    targets
}

pub(crate) fn tone_of(raw: &str) -> Tone {
    static IDIOMS: OnceLock<Vec<Regex>> = OnceLock::new();
    static ABSOLUTES: OnceLock<Regex> = OnceLock::new();
    static UNIVERSALS: OnceLock<Regex> = OnceLock::new();
    static EACH_OTHER: OnceLock<Regex> = OnceLock::new();
    static EXAMPLES: OnceLock<Regex> = OnceLock::new();
    static EXPLAINERS: OnceLock<Regex> = OnceLock::new();
    static HEDGES: OnceLock<Regex> = OnceLock::new();
    static CONDITIONS: OnceLock<Regex> = OnceLock::new();
    static MODALS: OnceLock<Regex> = OnceLock::new();
    static POSSIBILITY: OnceLock<Regex> = OnceLock::new();
    let idioms = IDIOMS.get_or_init(|| {
        [
            r"(?-u:\b)(?:do\s+not|don['’]t|never)\s+hesitate\s+to(?-u:\b)",
            r"(?-u:\b)(?:this|that|it)\s+(?:may|might)\s+have\s+caused(?-u:\b)",
            r"(?-u:\b)can(?:not|['’]t)\s+wait\s+to(?-u:\b)",
            r"(?-u:\b)not\s+(?:just|only|merely|simply)(?-u:\b)",
            r"(?-u:\b)or\s+not(?-u:\b)",
        ]
        .iter()
        .map(|source| {
            RegexBuilder::new(source)
                .case_insensitive(true)
                .build()
                .unwrap()
        })
        .collect()
    });
    let mut text = raw.to_owned();
    for idiom in idioms {
        text = idiom.replace_all(&text, " ").into_owned();
    }
    let universals = regex(&UNIVERSALS, r"(?i)(?-u:\b)(?:every|each)(?-u:\b)");
    let each_other = regex(&EACH_OTHER, r"(?i)(?-u:\b)each\s+other(?-u:\b)");
    let universal_count = universals.find_iter(&text).count() - each_other.find_iter(&text).count();
    let absolutes = count_re(
        &text,
        regex(
            &ABSOLUTES,
            r"(?i)(?-u:\b)(?:always|never|guarantee[sd]?|definitely|certainly|completely|entirely)(?-u:\b)",
        ),
    ) + universal_count;
    let examples = count_re(
        &text,
        regex(
            &EXAMPLES,
            r"(?i)(?-u:\b)(?:for\s+(?:example|instance)|such\s+as|e\.g\.)",
        ),
    );
    let explainers = count_re(
        &text,
        regex(
            &EXPLAINERS,
            r"(?i)(?-u:\b)(?:which|this|that)\s+means(?-u:\b)|(?-u:\b)in\s+other\s+words(?-u:\b)|(?-u:\b)i\.e\.",
        ),
    );
    let hedges: Vec<String> = regex(
        &HEDGES,
        r"(?i)(?-u:\b)(?:may|might|could|perhaps|possibly|probably|likely|usually|typically|often|sometimes|generally|roughly|approximately|nearly|almost|appears?\s+to|seems?\s+to|tends?\s+to|in\s+most\s+cases|in\s+some\s+cases)(?-u:\b)",
    )
    .find_iter(&text)
    .map(|m| one_line(&m.as_str().to_lowercase()))
    .collect();
    let conditions: Vec<String> = regex(
        &CONDITIONS,
        r"(?i)(?-u:\b)(?:unless|only\s+(?:if|when|after|before|once|while)|as\s+long\s+as|so\s+long\s+as|provided\s+that|otherwise|except\s+(?:when|if))(?-u:\b)",
    )
    .find_iter(&text)
    .map(|m| one_line(&m.as_str().to_lowercase()))
    .collect();
    Tone {
        absolutes,
        examples,
        explainers,
        negated: negation_targets(&text),
        hedge_words: hedges,
        conditions,
        modal_hedges: count_re(
            &text,
            regex(&MODALS, r"(?i)(?-u:\b)(?:may|might|could)(?-u:\b)"),
        ),
        possibility: count_re(
            &text,
            regex(&POSSIBILITY, r"(?i)(?-u:\b)(?:may|might|could|can)(?-u:\b)"),
        ),
    }
}

// ---- facts used by check ----

pub(crate) struct TextFacts {
    pub raw: String,
    pub cleaned: String,
    pub placeholders: Vec<String>,
    pub tags: Vec<String>,
    pub numbers: Vec<String>,
    pub digits: Vec<String>,
    pub identifiers: Vec<String>,
    pub entities: Vec<String>,
    pub acronyms: Vec<String>,
    pub quotes: Vec<String>,
    pub tone: Tone,
}

pub(crate) fn text_facts(raw: &str, strings: bool) -> TextFacts {
    let cleaned = strip_placeholders(raw, strings);
    let body = cleaned
        .split('\n')
        .filter(|line| !heading_line(line))
        .collect::<Vec<_>>()
        .join("\n");
    TextFacts {
        raw: raw.to_owned(),
        placeholders: placeholders_of(raw, strings),
        tags: tags_of(raw, strings),
        numbers: numbers_of(&cleaned, true),
        digits: numbers_of(&cleaned, false),
        identifiers: identifiers_of(raw, strings),
        entities: entities_of(&body),
        acronyms: acronyms_of(&body),
        quotes: quotes_of(&cleaned),
        tone: tone_of(&cleaned),
        cleaned,
    }
}

fn heading_line(line: &str) -> bool {
    static HEADING: OnceLock<Regex> = OnceLock::new();
    regex(&HEADING, r"^\s{0,3}#{1,6}\s").is_match(line)
}

pub fn looks_english(text: &str) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    if !is_latin_script(text) {
        return false;
    }
    const ENGLISH: &[&str] = &[
        "the", "and", "you", "your", "are", "were", "is", "to", "of", "it", "for", "this", "that",
        "with", "be", "not", "cannot", "can", "we", "our", "if", "have", "has", "they", "their",
        "but", "from", "will", "would", "should", "could", "may", "what", "which", "when", "there",
        "here", "how", "about", "into", "more", "all", "any", "just", "never", "always", "without",
    ];
    const FOREIGN: &[&str] = &[
        "de", "el", "al", "un", "que", "una", "para", "por", "como", "pero", "muy", "tu", "tus",
        "sus", "mis", "nuestro", "nuestra", "esta", "este", "der", "das", "und", "nicht", "ist",
        "ein", "eine", "mit", "für", "auf", "zu", "dem", "von", "sie", "wir", "ich", "auch",
        "sich", "oder", "aber", "wie", "wird", "les", "des", "une", "et", "dans", "avec", "vous",
        "nous", "qui", "cette", "sont", "votre", "vos", "não", "uma", "dos", "você", "seu", "sua",
        "mais", "il", "gli", "che", "di", "sono", "della", "nel", "più", "questo", "het", "een",
        "niet", "voor", "zijn", "dat", "maar", "ook",
    ];
    const BORROWED: &[&str] = &[
        "café",
        "résumé",
        "naïve",
        "fiancé",
        "fiancée",
        "déjà",
        "façade",
        "jalapeño",
        "piñata",
        "touché",
        "cliché",
        "entrée",
        "señor",
        "über",
        "crème",
        "brûlée",
        "pokémon",
        "beyoncé",
        "zoë",
        "noël",
        "doppelgänger",
        "smörgåsbord",
    ];
    let lower = text.to_lowercase();
    let words: Vec<&str> = regex(&WORD, r"\p{L}[\p{L}'’]*")
        .find_iter(&lower)
        .map(|m| m.as_str())
        .collect();
    let english = words.iter().filter(|word| ENGLISH.contains(word)).count();
    let foreign = words
        .iter()
        .filter(|word| {
            FOREIGN.contains(word)
                || (word.chars().any(|c| "áéíóúñüöäßçãõàèìòùâêîôûœ".contains(c))
                    && !BORROWED.contains(word))
        })
        .count();
    if words.len() >= 25 {
        return english as f64 / (words.len() as f64) >= 0.08
            || foreign as f64 / (words.len() as f64) < 0.04;
    }
    foreign <= english
}

pub fn document_looks_english(source: &str) -> bool {
    looks_english(&strip_placeholders(
        &fact_text(&protected_regions(source).prose),
        false,
    ))
}

// ---- markdown links, images, comments, tables ----

pub(crate) struct LinkPair {
    pub words: String,
    pub target: String,
}

pub(crate) struct Links {
    pub targets: Vec<String>,
    pub bare: Vec<String>,
}

struct InlineLink {
    image: bool,
    words: String,
    target: String,
}

fn destination(raw: &str) -> String {
    let raw = raw.trim();
    if raw.starts_with('<') && raw.ends_with('>') && raw.len() >= 2 {
        return raw[1..raw.len() - 1].to_owned();
    }
    raw.trim_start_matches('<').to_owned()
}

fn parse_inline_link(text: &str, start: usize) -> Option<(InlineLink, usize)> {
    let bytes = text.as_bytes();
    let mut at = start;
    let image = bytes.get(at) == Some(&b'!');
    if image {
        at += 1;
    }
    if bytes.get(at) != Some(&b'[') {
        return None;
    }
    at += 1;
    let text_start = at;
    let mut depth = 0usize;
    let mut close = None;
    while at < text.len() {
        let c = text[at..].chars().next().unwrap();
        if c == '\\' {
            at += c.len_utf8();
            if let Some(next) = text[at..].chars().next() {
                at += next.len_utf8();
            }
            continue;
        }
        if c == '[' {
            depth += 1;
        } else if c == ']' {
            if depth == 0 {
                close = Some(at);
                break;
            }
            depth -= 1;
        }
        at += c.len_utf8();
    }
    let close = close?;
    let words = &text[text_start..close];
    if words.contains('[') && words.contains("![") {
        // Nested images inside a link are rare and read by the linked-image rule.
    }
    at = close + 1;
    if bytes.get(at) != Some(&b'(') {
        return None;
    }
    at += 1;
    while at < text.len() && text[at..].chars().next().is_some_and(char::is_whitespace) {
        at += text[at..].chars().next().unwrap().len_utf8();
    }
    let target_start = at;
    if bytes.get(at) == Some(&b'<') {
        let end = text[at + 1..].find('>')?;
        at += 1 + end + 1;
    } else {
        while at < text.len() {
            let c = text[at..].chars().next().unwrap();
            if c.is_whitespace() || matches!(c, ')' | '>' | '[' | ']') {
                break;
            }
            at += c.len_utf8();
        }
    }
    let target = text[target_start..at].to_owned();
    let after_target = at;
    while at < text.len()
        && text[at..]
            .chars()
            .next()
            .is_some_and(|c| c == ' ' || c == '\t')
    {
        at += 1;
    }
    if let Some(quote) = text[at..].chars().next()
        && matches!(quote, '"' | '\'' | '(')
    {
        let closer = if quote == '(' { ')' } else { quote };
        let end = text[at + 1..].find(closer)?;
        at += 1 + end + 1;
        while at < text.len()
            && text[at..]
                .chars()
                .next()
                .is_some_and(|c| c == ' ' || c == '\t')
        {
            at += 1;
        }
    }
    if bytes.get(at) != Some(&b')') {
        let _ = after_target;
        return None;
    }
    Some((
        InlineLink {
            image,
            words: words.replace('\n', " ").trim().to_lowercase(),
            target: destination(&target),
        },
        at + 1,
    ))
}

fn scan_definitions(source: &str) -> Vec<(String, String, usize, usize)> {
    static DEFINITION: OnceLock<Regex> = OnceLock::new();
    static BLOCK_END: OnceLock<Regex> = OnceLock::new();
    let definition = regex(&DEFINITION, r"^[ \t]{0,3}\[([^\[\]\n]+)\]:[ \t]*(\S*)");
    let block_end = regex(
        &BLOCK_END,
        r"^[ \t]{0,3}(?:#{1,6}(?:[ \t]|$)|(?:[-*_][ \t]*){3,}$|=+[ \t]*$)|-->[ \t]*$",
    );
    let lines: Vec<&str> = source.split('\n').collect();
    let mut found = Vec::new();
    let mut in_paragraph = false;
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index];
        let start = if in_paragraph {
            None
        } else {
            definition.captures(line).and_then(|caps| {
                let label = caps.get(1)?.as_str();
                if label.starts_with('^') {
                    return None;
                }
                Some((label.to_owned(), caps.get(2)?.as_str().to_owned()))
            })
        };
        if let Some((label, inline)) = start {
            let inline_empty = inline.is_empty();
            let target = if !inline_empty {
                Some(inline)
            } else {
                lines
                    .get(index + 1)
                    .map(|next| next.split_whitespace().next().unwrap_or("").to_owned())
                    .filter(|value| !value.is_empty())
            };
            if let Some(target) = target {
                let last = if inline_empty { index + 1 } else { index };
                found.push((label, target, index, last));
                index = last + 1;
                continue;
            }
        }
        in_paragraph = !line.trim().is_empty() && !block_end.is_match(line);
        index += 1;
    }
    found
}

fn label_of(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn definitions_of(source: &str) -> HashMap<String, String> {
    let mut definitions = HashMap::new();
    for (label, target, _, _) in scan_definitions(source) {
        definitions.entry(label_of(&label)).or_insert(target);
    }
    definitions
}

pub(crate) fn link_pairs_of(source: &str) -> Vec<LinkPair> {
    let mut pairs = Vec::new();
    let mut at = 0usize;
    while at < source.len() {
        if let Some((link, end)) = parse_inline_link(source, at) {
            if !link.image {
                pairs.push(LinkPair {
                    words: link.words,
                    target: link.target,
                });
            }
            at = end;
            continue;
        }
        at += source[at..].chars().next().map_or(1, char::len_utf8);
    }
    pairs
}

pub(crate) fn links_of(source: &str) -> Links {
    static BARE: OnceLock<Regex> = OnceLock::new();
    static DESTINATION: OnceLock<Regex> = OnceLock::new();
    let mut targets = Vec::new();
    let mut images = Vec::new();
    let mut at = 0usize;
    while at < source.len() {
        if let Some((link, end)) = parse_inline_link(source, at) {
            if link.image {
                images.push(link.target.clone());
            }
            targets.push(link.target);
            at = end;
            continue;
        }
        at += source[at..].chars().next().map_or(1, char::len_utf8);
    }
    let definitions = definitions_of(source);
    for (_, target, _, _) in scan_definitions(source) {
        targets.push(target);
    }
    // Reference uses: [label], [text][label] and [text][].
    let mut at = 0usize;
    while at < source.len() {
        let bytes = source.as_bytes();
        if bytes[at] == b'[' {
            let before = source[..at].chars().next_back();
            if !before.is_some_and(|c| matches!(c, '!' | ']' | '\\'))
                && let Some(close) = source[at + 1..].find(']')
            {
                {
                    let close = at + 1 + close;
                    let first = &source[at + 1..close];
                    if !first.starts_with('^') {
                        let mut label = first.to_owned();
                        let mut end = close + 1;
                        if source.as_bytes().get(end) == Some(&b'[')
                            && let Some(second_close) = source[end + 1..].find(']')
                        {
                            let second = &source[end + 1..end + 1 + second_close];
                            if !second.is_empty() {
                                label = second.to_owned();
                            }
                            end += second_close + 2;
                        }
                        let next = source[end..].chars().next();
                        if !matches!(next, Some('(') | Some(':'))
                            && let Some(target) = definitions.get(&label_of(&label))
                        {
                            targets.push(target.clone());
                            at = end;
                            continue;
                        }
                    }
                }
            }
        }
        at += source[at..].chars().next().map_or(1, char::len_utf8);
    }
    // Drop inline destinations so a URL inside a link is not counted twice.
    let stripped = regex(&DESTINATION, r"\]\([^)\[\]]*\)").replace_all(source, "]");
    let bare: Vec<String> = regex(&BARE, r#"https?://[^\s)\]>"'|]+"#)
        .find_iter(&stripped)
        .map(|m| {
            let mut url = m.as_str().to_owned();
            while let Some(last) = url.chars().last()
                && matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~')
            {
                url.pop();
            }
            url
        })
        .collect();
    targets.sort();
    let mut bare = bare;
    bare.sort();
    let _ = images;
    Links { targets, bare }
}

pub(crate) fn comments_of(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut at = 0usize;
    while let Some(open) = source[at..].find("<!--").map(|offset| at + offset) {
        let Some(close) = source[open + 4..]
            .find("-->")
            .map(|offset| open + 4 + offset)
        else {
            break;
        };
        let comment = &source[open..close + 3];
        found.push(comment.split_whitespace().collect::<Vec<_>>().join(" "));
        at = close + 3;
    }
    found
}

pub(crate) fn images_of(source: &str) -> Vec<String> {
    let mut images = Vec::new();
    let mut at = 0usize;
    while at < source.len() {
        if let Some((link, end)) = parse_inline_link(source, at) {
            if link.image {
                images.push(format!("({})", link.target));
            }
            at = end;
            continue;
        }
        at += source[at..].chars().next().map_or(1, char::len_utf8);
    }
    let definitions = definitions_of(source);
    let mut at = 0usize;
    while at < source.len() {
        let bytes = source.as_bytes();
        if bytes[at] == b'!'
            && bytes.get(at + 1) == Some(&b'[')
            && let Some(close) = source[at + 2..].find(']')
        {
            {
                let close = at + 2 + close;
                let first = &source[at + 2..close];
                let mut label = first.to_owned();
                let mut end = close + 1;
                if source.as_bytes().get(end) == Some(&b'[')
                    && let Some(second_close) = source[end + 1..].find(']')
                {
                    let second = &source[end + 1..end + 1 + second_close];
                    if !second.is_empty() {
                        label = second.to_owned();
                    }
                    end += second_close + 2;
                }
                if !matches!(source[end..].chars().next(), Some('(') | Some(':'))
                    && let Some(target) = definitions.get(&label_of(&label))
                {
                    images.push(format!("({target})"));
                    at = end;
                    continue;
                }
            }
        }
        at += source[at..].chars().next().map_or(1, char::len_utf8);
    }
    images
}

pub(crate) struct Tables {
    pub rows: usize,
    pub separators: usize,
    pub columns: usize,
}

pub(crate) fn tables_of(source: &str) -> Tables {
    use super::markdown::{cell_texts, delimiter_row, table_row_flags};
    let lines: Vec<String> = source.split('\n').map(str::to_owned).collect();
    let flags = table_row_flags(&lines);
    let rows: Vec<&String> = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| flags[*index])
        .map(|(_, line)| line)
        .collect();
    let widths: Vec<usize> = rows.iter().map(|line| cell_texts(line).len()).collect();
    Tables {
        rows: rows.len(),
        separators: rows.iter().filter(|line| delimiter_row(line)).count(),
        columns: widths.iter().copied().max().unwrap_or(0),
    }
}

pub(crate) struct Heading {
    pub level: usize,
    #[allow(dead_code)]
    pub text: String,
}

pub(crate) fn headings_of(source: &str) -> Vec<Heading> {
    let mut found = Vec::new();
    for line in source.split('\n') {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if indent > 3 {
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let rest = &trimmed[hashes..];
        if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
            continue;
        }
        let text = rest
            .trim()
            .trim_end_matches('#')
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == ' ')
            .collect::<String>()
            .trim()
            .to_owned();
        found.push(Heading {
            level: hashes,
            text,
        });
    }
    found
}

pub(crate) struct Lists {
    pub numbered: usize,
    pub bullets: usize,
    pub checked: usize,
    pub unchecked: usize,
}

pub(crate) fn lists_of(source: &str) -> Lists {
    static LIST: OnceLock<Regex> = OnceLock::new();
    static THEMATIC: OnceLock<Regex> = OnceLock::new();
    static TASK: OnceLock<Regex> = OnceLock::new();
    let list = regex(
        &LIST,
        r"^[ \t]*(?:>[ \t]*)*(?:([-*+])|((?-u:\d){1,3})[.)])[ \t]+(\S.*)$",
    );
    let thematic = regex(
        &THEMATIC,
        r"^[ \t]*(?:-[ \t]*){3,}$|^[ \t]*(?:\*[ \t]*){3,}$|^[ \t]*(?:_[ \t]*){3,}$",
    );
    let task = regex(&TASK, r"^\[([ xX])\](?:[ \t]|$)");
    let mut lists = Lists {
        numbered: 0,
        bullets: 0,
        checked: 0,
        unchecked: 0,
    };
    for line in source.split('\n') {
        let Some(caps) = list.captures(line) else {
            continue;
        };
        if thematic.is_match(line) {
            continue;
        }
        if caps.get(2).is_none() {
            lists.bullets += 1;
        } else {
            lists.numbered += 1;
        }
        if let Some(boxed) = task.captures(caps.get(3).unwrap().as_str()) {
            if &boxed[1] == " " {
                lists.unchecked += 1;
            } else {
                lists.checked += 1;
            }
        }
    }
    lists
}

pub(crate) fn inline_code_of(prose: &str) -> Vec<String> {
    let mut codes: Vec<String> = code_span_texts(prose);
    codes.sort();
    codes
}

pub fn code_spans_of(text: &str) -> Vec<(usize, usize)> {
    code_spans(text)
}

// ---- factText ----

fn blank_definitions(text: &str) -> String {
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    for (_, _, first, last) in scan_definitions(text) {
        for line in lines.iter_mut().take(last + 1).skip(first) {
            *line = " ".repeat(line.chars().count());
        }
    }
    lines.join("\n")
}

fn opens_paragraph(text: &str, line_start: usize) -> bool {
    if line_start == 0 {
        return true;
    }
    let previous = text[..line_start.saturating_sub(1)]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let line = &text[previous..line_start.saturating_sub(1)];
    line.trim().is_empty() || {
        static HEADING: OnceLock<Regex> = OnceLock::new();
        regex(&HEADING, r"^ {0,3}#{1,6}(?:[ \t]|$)").is_match(line)
    }
}

fn lowercase_labels(text: &str) -> String {
    static BOLD: OnceLock<Regex> = OnceLock::new();
    let bold = regex(
        &BOLD,
        r"^([ \t]*)((?:[-*+]|(?-u:\d){1,3}[.)])[ \t]+)?(\[?)\*\*([^*\n]{3,60}?)\*\*",
    );
    let mut out = String::new();
    let mut cursor = 0usize;
    for line in text.split_inclusive('\n') {
        let line_start = cursor;
        cursor += line.len();
        let Some(caps) = bold.captures(line) else {
            out.push_str(line);
            continue;
        };
        let whole = caps.get(0).unwrap();
        let indent = caps.get(1).map_or("", |m| m.as_str());
        let marker = caps.get(2).map_or("", |m| m.as_str());
        let bracket = caps.get(3).map_or("", |m| m.as_str());
        let label = caps.get(4).map_or("", |m| m.as_str());
        if marker.is_empty() && !opens_paragraph(text, line_start + whole.start()) {
            out.push_str(line);
            continue;
        }
        let rewritten = if looks_title_cased(label, 3) {
            label.to_lowercase()
        } else {
            label.to_owned()
        };
        out.push_str(&line[..whole.start()]);
        out.push_str(indent);
        out.push_str(marker);
        out.push_str(bracket);
        out.push_str("**");
        out.push_str(&rewritten);
        out.push_str("**");
        out.push_str(&line[whole.end()..]);
    }
    out
}

fn remove_list_markers(text: &str) -> String {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let item = regex(
        &ITEM,
        r"^([ \t]*(?:>[ \t]*)*)([-*+](?:[ \t]+|$)|(?-u:\d){1,3}[.)][ \t]+)",
    );
    let label = regex(&LABEL, r"^([ \t]*(?:>[ \t]*)*)\*\*(?-u:\d){1,3}[.)][ \t]+");
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        if let Some(caps) = label.captures(line) {
            out.push_str(caps.get(1).unwrap().as_str());
            out.push_str("**");
            out.push_str(&line[caps.get(0).unwrap().end()..]);
            continue;
        }
        if let Some(caps) = item.captures(line) {
            let marker = caps.get(2).unwrap().as_str();
            let numbered = marker.chars().next().is_some_and(|c| c.is_ascii_digit());
            let end = caps.get(0).unwrap().end();
            if numbered && line[end..].trim().is_empty() {
                out.push_str(line);
                continue;
            }
            let lead = caps.get(1).unwrap().as_str().trim_start();
            out.push_str(lead);
            out.push_str(&line[end..]);
            continue;
        }
        out.push_str(line);
    }
    out
}

fn replace_inline_code(text: &str) -> String {
    let spans = code_spans(text);
    replace_spans(text, &spans)
}

fn replace_spans(text: &str, spans: &[(usize, usize)]) -> String {
    let mut out = String::new();
    let mut cursor = 0usize;
    for (start, end) in spans {
        out.push_str(&text[cursor..*start]);
        out.push(' ');
        cursor = *end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn blank_line_after(chars: &[char], at: usize) -> bool {
    let mut k = at + 1;
    while k < chars.len() && (chars[k] == ' ' || chars[k] == '\t') {
        k += 1;
    }
    k >= chars.len() || chars[k] == '\n'
}

fn remove_star_emphasis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '*' {
            let prev_ok = i == 0 || !(is_word(chars[i - 1]) || chars[i - 1] == '*');
            let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
            if prev_ok && next_ok {
                let mut j = i + 1;
                let mut matched = false;
                while j < chars.len() {
                    if chars[j] == '\n' && blank_line_after(&chars, j) {
                        break;
                    }
                    if chars[j] == '*' {
                        if j > i + 1
                            && !chars[j - 1].is_whitespace()
                            && (j + 1 >= chars.len()
                                || !(is_word(chars[j + 1]) || chars[j + 1] == '*'))
                        {
                            out.extend(&chars[i + 1..j]);
                            i = j + 1;
                            matched = true;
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

fn remove_underscore_emphasis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '_' {
            let prev_ok = i == 0 || !is_word(chars[i - 1]);
            let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace();
            if prev_ok && next_ok {
                let mut j = i + 1;
                let mut matched = false;
                while j < chars.len() {
                    if chars[j] == '\n' && blank_line_after(&chars, j) {
                        break;
                    }
                    if chars[j] == '_' {
                        let inside_word = j > 0
                            && j + 1 < chars.len()
                            && is_word(chars[j - 1])
                            && is_word(chars[j + 1]);
                        if inside_word {
                            j += 1;
                            continue;
                        }
                        if j > i + 1
                            && !chars[j - 1].is_whitespace()
                            && (j + 1 >= chars.len() || !is_word(chars[j + 1]))
                        {
                            out.extend(&chars[i + 1..j]);
                            i = j + 1;
                            matched = true;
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

fn remove_empty_numbered_items(text: &str) -> String {
    static EMPTY: OnceLock<Regex> = OnceLock::new();
    let empty = regex(&EMPTY, r"^[ \t]*(?-u:\d){1,3}[.)][ \t]*$");
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let previous_blank = index == 0 || lines[index - 1].trim().is_empty();
        if previous_blank && empty.is_match(line) {
            out.push(String::new());
        } else {
            out.push((*line).to_owned());
        }
    }
    out.join("\n")
}

pub(crate) fn fact_text(prose: &str) -> String {
    static FOOTNOTE: OnceLock<Regex> = OnceLock::new();
    static URL: OnceLock<Regex> = OnceLock::new();
    static QUOTE: OnceLock<Regex> = OnceLock::new();
    static BOLD: OnceLock<Regex> = OnceLock::new();
    let text = remove_comments(prose, " ");
    let text = blank_definitions(&text);
    let text = lowercase_labels(&text);
    let text = remove_list_markers(&text);
    let text = replace_inline_code(&text);
    let text = unwrap_links(&text);
    let text = regex(&FOOTNOTE, r"\[\^[^\[\]\s]{1,80}\]:?").replace_all(&text, "");
    let text = regex(&URL, r#"https?://[^\s)\]>"'|]+"#).replace_all(&text, " ");
    let text = remove_empty_numbered_items(&text);
    let text = regex(&QUOTE, r"(?m)^[ \t]*>+[ \t]?").replace_all(&text, "");
    let text = regex(&BOLD, r"\*\*|__|~~").replace_all(&text, "");
    let text = remove_star_emphasis(&text);
    remove_underscore_emphasis(&text)
}

// A block's raw text with code spans blanked, as `facts.mjs` uses for inline code.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_other_is_not_a_universal() {
        assert_eq!(tone_of("They help each other every day.").absolutes, 1);
        assert_eq!(tone_of("They help each other.").absolutes, 0);
    }

    #[test]
    fn percent_numbered_placeholder_without_a_name_suffix_still_counts() {
        assert_eq!(placeholders_of("Hello %1!", true), ["%1"]);
        assert_eq!(placeholders_of("a %1!a!b! b", true), ["%1"]);
        assert_eq!(placeholders_of("a %1!x y! b", true), ["%1"]);
        assert_eq!(placeholders_of("a %1!x! b", true), ["%1!x!"]);
        assert_eq!(placeholders_of("a %12!abc! b", true), ["%12!abc!"]);
    }

    #[test]
    fn printf_plain_types_allow_a_letter_after_them() {
        assert_eq!(placeholders_of("a %dpx b", false), ["%d"]);
        assert_eq!(placeholders_of("a %dx%d b", false), ["%d", "%d"]);
        assert_eq!(placeholders_of("a %sKB b", false), ["%s"]);
    }

    #[test]
    fn printf_length_modifiers_still_reject_a_trailing_letter() {
        assert!(placeholders_of("a %lldx b", false).is_empty());
    }

    #[test]
    fn numbers_backtrack_like_the_upstream_regex() {
        assert_eq!(numbers_of("2.5em", false), ["2"]);
        assert_eq!(numbers_of("2020,the", false), ["2020"]);
        assert_eq!(numbers_of("1,2.5em", false), ["12"]);
        assert!(numbers_of("1,234em", false).is_empty());
    }

    #[test]
    fn percent_words_match_case_insensitively() {
        assert_eq!(numbers_of("50 Percent", false), ["50%"]);
        assert_eq!(numbers_of("50 per cent", false), ["50%"]);
    }

    #[test]
    fn entities_strip_a_trailing_punctuation_run() {
        assert_eq!(entities_of("I met Alice,\" said Bob."), ["Alice", "Bob"]);
    }

    #[test]
    fn entities_accept_possessive_names_but_not_camel_case() {
        assert_eq!(entities_of("I met Alice's car today."), ["Alice"]);
        assert!(entities_of("I like JavaScript a lot.").is_empty());
    }

    #[test]
    fn tone_collapses_whitespace_inside_hedges_and_conditions() {
        assert_eq!(tone_of("It seems\nto work.").hedge_words, ["seems to"]);
        assert_eq!(tone_of("Only\nif you try.").conditions, ["only if"]);
    }
}
