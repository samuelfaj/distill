// Modified for Distill by Samuel Fajreldines, 2026.
//! The regex-free JavaScript reader and the defect sites it finds (upstream
//! `tokenize`, `sitesOf`, `apply`, `say`, `sample` in `lib/mutate.mjs`).

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

/// One token and the bytes it spans. `head` is set on the `)` that closes an
/// `if`, `while`, `for` or `with` head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub head: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ident,
    Punct,
    Number,
    String,
    Template,
    Regex,
}

/// One place an edit can be made: replace `source[start..end]` with `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub file: String,
    pub op: &'static str,
    pub start: usize,
    pub end: usize,
    pub from: String,
    pub to: String,
    pub line: usize,
    pub col: usize,
    pub why: String,
}

const PUNCT: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=",
    "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
    "<<", ">>", "**",
];

const KEYWORDS_BEFORE_VALUE: &[&str] = &[
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
    "import",
    "export",
    "default",
    "function",
    "if",
    "while",
    "for",
    "switch",
    "with",
    "var",
    "let",
    "const",
];

const REGEX_AFTER: &[&str] = &[
    "(", ",", "=", ":", "[", "!", "&", "|", "?", "{", "}", ";", "+", "-", "*", "%", "<", ">", "~",
    "^", "=>", "==", "===", "!=", "!==", "&&", "||", "??", "<=", ">=", "+=", "-=", "*=", "/=",
    "%=", "&&=", "||=", "??=", "&=", "|=", "^=", "**", "**=", "<<", ">>", ">>>", "<<=", ">>=",
    ">>>=", "...",
];

const CONTROL_HEADS: &[&str] = &["if", "while", "for", "with"];

const REGEX_AFTER_CHARS: &str = "(,=:[!&|?{;>";

const COMPARE: &[(&str, &str)] = &[
    ("<", "<="),
    ("<=", "<"),
    (">", ">="),
    (">=", ">"),
    ("===", "!=="),
    ("!==", "==="),
    ("==", "!="),
    ("!=", "=="),
];

const LOGIC: &[(&str, &str)] = &[("&&", "||"), ("||", "&&")];

const ARITHMETIC: &[(&str, &str)] = &[("+", "-"), ("-", "+"), ("*", "/"), ("/", "*"), ("%", "*")];

fn char_at(source: &str, at: usize) -> Option<char> {
    source.get(at..).and_then(|rest| rest.chars().next())
}

/// How far a backslash at `at` and the character it escapes reach. An escape
/// advances by the escaped character's UTF-8 length, not by one byte.
fn escaped_len(source: &str, at: usize) -> usize {
    1 + char_at(source, at + 1).map_or(0, char::len_utf8)
}

fn skip_string(source: &str, at: usize) -> usize {
    let Some(quote) = char_at(source, at) else {
        return source.len();
    };
    let mut j = at + quote.len_utf8();
    while j < source.len() {
        let Some(c) = char_at(source, j) else {
            break;
        };
        if c == quote || c == '\n' {
            break;
        }
        j += if c == '\\' {
            escaped_len(source, j)
        } else {
            c.len_utf8()
        };
    }
    let end = if char_at(source, j) == Some(quote) {
        j + quote.len_utf8()
    } else {
        j
    };
    end.min(source.len())
}

fn skip_braces(source: &str, at: usize) -> usize {
    let mut depth = 0i32;
    let mut j = at;
    let mut last = '\0';
    while j < source.len() {
        let Some(c) = char_at(source, j) else {
            break;
        };
        if c == '\'' || c == '"' {
            j = skip_string(source, j);
            last = c;
            continue;
        }
        if c == '`' {
            j = skip_template(source, j);
            last = c;
            continue;
        }
        if c == '/' && char_at(source, j + 1) == Some('/') {
            while j < source.len() && char_at(source, j) != Some('\n') {
                j += 1;
            }
            continue;
        }
        if c == '/' && char_at(source, j + 1) == Some('*') {
            let end = source[j + 2..].find("*/").map(|offset| j + 2 + offset + 2);
            j = end.unwrap_or(source.len());
            continue;
        }
        if c == '/' && (last == '\0' || REGEX_AFTER_CHARS.contains(last)) {
            let end = skip_regex(source, j);
            if end > j {
                j = end;
                last = ')';
                continue;
            }
        }
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                return j + 1;
            }
        }
        if !js_space(c) {
            last = c;
        }
        j += c.len_utf8();
    }
    source.len()
}

fn skip_template(source: &str, at: usize) -> usize {
    let mut j = at + 1;
    while j < source.len() {
        let Some(c) = char_at(source, j) else {
            break;
        };
        if c == '\\' {
            j += escaped_len(source, j);
            continue;
        }
        if c == '`' {
            return j + 1;
        }
        if c == '$' && char_at(source, j + 1) == Some('{') {
            j = skip_braces(source, j + 1);
            continue;
        }
        j += c.len_utf8();
    }
    source.len()
}

fn skip_regex(source: &str, at: usize) -> usize {
    let mut in_class = false;
    let mut j = at + 1;
    while j < source.len() {
        let Some(c) = char_at(source, j) else {
            break;
        };
        if c == '\n' {
            return at;
        }
        if c == '\\' {
            j += escaped_len(source, j);
            continue;
        }
        if in_class {
            if c == ']' {
                in_class = false;
            }
            j += c.len_utf8();
            continue;
        }
        if c == '[' {
            in_class = true;
        } else if c == '/' {
            let mut end = j + 1;
            while let Some(next) = char_at(source, end)
                && next.is_ascii_alphabetic()
            {
                end += 1;
            }
            return end;
        }
        j += c.len_utf8();
    }
    at
}

pub(crate) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

static IDENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{ID_Start}$_#][\p{ID_Continue}$\u{200c}\u{200d}]*")
        .expect("identifier pattern")
});

fn number_end(source: &str, at: usize) -> Option<usize> {
    let rest = &source[at..];
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'0' {
        let base: Option<fn(char) -> bool> = match bytes[1] {
            b'x' | b'X' => Some(|c: char| c.is_ascii_hexdigit() || c == '_'),
            b'b' | b'B' => Some(|c: char| matches!(c, '0' | '1' | '_')),
            b'o' | b'O' => Some(|c: char| matches!(c, '0'..='7' | '_')),
            _ => None,
        };
        if let Some(ok) = base {
            let mut j = at + 2;
            let mut count = 0;
            while let Some(c) = char_at(source, j)
                && ok(c)
            {
                j += 1;
                count += 1;
            }
            if count > 0 {
                if char_at(source, j) == Some('n') {
                    j += 1;
                }
                return Some(j);
            }
        }
    }
    let mut j = at;
    let mut digits = 0;
    if char_at(source, j) == Some('.') {
        j += 1;
        while let Some(c) = char_at(source, j)
            && (c.is_ascii_digit() || c == '_')
        {
            j += c.len_utf8();
            digits += 1;
        }
        if digits == 0 {
            return None;
        }
    } else {
        while let Some(c) = char_at(source, j)
            && (c.is_ascii_digit() || c == '_')
            && (c.is_ascii_digit() || c == '_')
        {
            j += c.len_utf8();
            digits += 1;
        }
        if digits == 0 {
            return None;
        }
        if char_at(source, j) == Some('.') {
            j += 1;
            while let Some(c) = char_at(source, j)
                && (c.is_ascii_digit() || c == '_')
            {
                j += c.len_utf8();
            }
        }
    }
    if let Some(c) = char_at(source, j)
        && (c == 'e' || c == 'E')
    {
        let mut k = j + 1;
        if matches!(char_at(source, k), Some('+' | '-')) {
            k += 1;
        }
        let mut exponent = 0;
        while let Some(d) = char_at(source, k)
            && d.is_ascii_digit()
        {
            k += 1;
            exponent += 1;
        }
        if exponent > 0 {
            j = k;
        }
    }
    if char_at(source, j) == Some('n') {
        j += 1;
    }
    Some(j)
}

/// The tokens of `source`, in order, with strings, comments, regular
/// expressions and template text left whole.
pub fn tokenize(source: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let push = |tokens: &mut Vec<Token>, kind: Kind, start: usize, end: usize| {
        tokens.push(Token {
            kind,
            text: source[start..end].to_owned(),
            start,
            end,
            head: false,
        });
    };
    let mut heads: Vec<bool> = Vec::new();
    let is_head = |tokens: &[Token]| {
        let mut k = tokens.len() as isize - 2;
        if k >= 1 && tokens[k as usize].text == "await" && tokens[(k - 1) as usize].text == "for" {
            k -= 1;
        }
        if k < 0 {
            return false;
        }
        let token = &tokens[k as usize];
        let before = if k >= 1 {
            Some(&tokens[(k - 1) as usize])
        } else {
            None
        };
        token.kind == Kind::Ident
            && CONTROL_HEADS.contains(&token.text.as_str())
            && !(before.is_some_and(|before| {
                before.kind == Kind::Punct && (before.text == "." || before.text == "?.")
            }))
    };
    let mut i = if source.starts_with("#!") {
        source.find('\n').unwrap_or(source.len())
    } else {
        0
    };
    while i < source.len() {
        let Some(c) = char_at(source, i) else {
            break;
        };
        if js_space(c) {
            i += c.len_utf8();
            continue;
        }
        if c == '/' && char_at(source, i + 1) == Some('/') {
            while i < source.len() && char_at(source, i) != Some('\n') {
                i += 1;
            }
            continue;
        }
        if c == '/' && char_at(source, i + 1) == Some('*') {
            let end = source[i + 2..].find("*/").map(|offset| i + 2 + offset + 2);
            i = end.unwrap_or(source.len());
            continue;
        }
        if c == '\'' || c == '"' {
            let end = skip_string(source, i);
            push(&mut tokens, Kind::String, i, end);
            i = end;
            continue;
        }
        if c == '`' {
            let end = skip_template(source, i);
            push(&mut tokens, Kind::Template, i, end);
            i = end;
            continue;
        }
        if (c.is_ascii_digit()
            || (c == '.' && char_at(source, i + 1).is_some_and(|d| d.is_ascii_digit())))
            && let Some(end) = number_end(source, i)
        {
            push(&mut tokens, Kind::Number, i, end);
            i = end;
            continue;
        }
        if let Some(found) = IDENT.find(&source[i..]) {
            let end = i + found.end();
            push(&mut tokens, Kind::Ident, i, end);
            i = end;
            continue;
        }
        if c == '/' {
            let before = tokens.last();
            let regex_here = match before {
                None => true,
                Some(token) => match token.kind {
                    Kind::Punct => REGEX_AFTER.contains(&token.text.as_str()) || token.head,
                    Kind::Ident => KEYWORDS_BEFORE_VALUE.contains(&token.text.as_str()),
                    _ => false,
                },
            };
            let end = if regex_here { skip_regex(source, i) } else { i };
            if end > i {
                push(&mut tokens, Kind::Regex, i, end);
                i = end;
                continue;
            }
        }
        let long = PUNCT.iter().find(|punct| source[i..].starts_with(**punct));
        let single = &source[i..i + c.len_utf8()];
        let text = long.copied().unwrap_or(single);
        let end = i + text.len();
        push(&mut tokens, Kind::Punct, i, end);
        if text == "(" {
            heads.push(is_head(&tokens));
        } else if text == ")"
            && let Some(last) = tokens.last_mut()
        {
            last.head = heads.pop().unwrap_or(false);
        }
        i = end;
    }
    tokens
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn line_at(starts: &[usize], offset: usize) -> usize {
    let mut low = 0;
    let mut high = starts.len() - 1;
    while low < high {
        let mid = (low + high).div_ceil(2);
        if starts[mid] <= offset {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low + 1
}

fn closer(tokens: &[Token], index: usize) -> isize {
    let mut depth = 0;
    for (offset, token) in tokens[index..].iter().enumerate() {
        let text = if token.kind == Kind::Punct {
            token.text.as_str()
        } else {
            ""
        };
        if matches!(text, "(" | "[" | "{") {
            depth += 1;
        } else if matches!(text, ")" | "]" | "}") {
            depth -= 1;
            if depth == 0 {
                return (index + offset) as isize;
            }
        }
    }
    -1
}

fn opens(token: Option<&Token>) -> bool {
    token.is_some_and(|token| {
        token.kind == Kind::Punct && matches!(token.text.as_str(), "(" | "[" | "{")
    })
}

fn closes(token: Option<&Token>) -> bool {
    token.is_some_and(|token| {
        token.kind == Kind::Punct && matches!(token.text.as_str(), ")" | "]" | "}")
    })
}

fn first_parameter(tokens: &[Token], index: usize) -> Option<String> {
    let mut depth = 0i32;
    let mut j = index;
    while j > 0 {
        j -= 1;
        let token = &tokens[j];
        if closes(Some(token)) && token.text == "}" {
            depth += 1;
            continue;
        }
        if !(opens(Some(token)) && token.text == "{") {
            continue;
        }
        if depth > 0 {
            depth -= 1;
            continue;
        }
        let before = j.checked_sub(1).and_then(|k| tokens.get(k));
        let mut list_open: isize = -1;
        if before.is_some_and(|before| before.kind == Kind::Punct && before.text == ")") {
            let mut nest = 0i32;
            let mut k = j;
            while k > 0 {
                k -= 1;
                if closes(tokens.get(k)) {
                    nest += 1;
                } else if opens(tokens.get(k)) {
                    nest -= 1;
                    if nest == 0 {
                        list_open = k as isize;
                        break;
                    }
                }
            }
            let head = if list_open >= 1 {
                tokens.get(list_open as usize - 1)
            } else {
                None
            };
            if list_open == -1
                || head.is_some_and(|head| {
                    head.kind == Kind::Ident
                        && ["if", "for", "while", "switch", "catch", "with"]
                            .contains(&head.text.as_str())
                })
            {
                continue;
            }
            let first = tokens.get(list_open as usize + 1);
            return first.and_then(|first| {
                (first.kind == Kind::Ident && !KEYWORDS_BEFORE_VALUE.contains(&first.text.as_str()))
                    .then(|| first.text.clone())
            });
        }
        if before.is_some_and(|before| before.kind == Kind::Punct && before.text == "=>") {
            let params = j.checked_sub(2).and_then(|k| tokens.get(k));
            if let Some(params) = params {
                if params.kind == Kind::Ident {
                    return Some(params.text.clone());
                }
                if params.kind == Kind::Punct && params.text == ")" {
                    let mut nest = 0i32;
                    let mut k = j - 2;
                    loop {
                        if closes(tokens.get(k)) {
                            nest += 1;
                        } else if opens(tokens.get(k)) {
                            nest -= 1;
                            if nest == 0 {
                                return tokens.get(k + 1).and_then(|first| {
                                    (first.kind == Kind::Ident).then(|| first.text.clone())
                                });
                            }
                        }
                        if k == 0 {
                            break;
                        }
                        k -= 1;
                    }
                }
            }
            return None;
        }
    }
    None
}

fn ends_operand(token: Option<&Token>) -> bool {
    token.is_some_and(|token| {
        matches!(
            token.kind,
            Kind::Number | Kind::String | Kind::Template | Kind::Regex
        ) || (token.kind == Kind::Ident && !KEYWORDS_BEFORE_VALUE.contains(&token.text.as_str()))
            || (token.kind == Kind::Punct && matches!(token.text.as_str(), ")" | "]"))
    })
}

fn wordlike(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub struct Region<'a> {
    pub file: &'a str,
    pub from: usize,
    pub to: usize,
}

impl Default for Region<'_> {
    fn default() -> Self {
        Self {
            file: "",
            from: 1,
            to: usize::MAX,
        }
    }
}

/// The text between a string token's quotes. The quotes are ASCII, but the
/// content is cut by character index: a byte slice at `len - 1` would split a
/// multibyte character that ends the string.
fn string_content(text: &str) -> &str {
    let Some((_, first)) = text.char_indices().next() else {
        return "";
    };
    let start = first.len_utf8();
    let end = text.char_indices().last().map_or(start, |(at, _)| at);
    text.get(start..end).unwrap_or("")
}

/// Every single edit the tool knows how to make, in the order they appear.
pub fn sites_of(source: &str, region: Region<'_>) -> Vec<Site> {
    let tokens = tokenize(source);
    let starts = line_starts(source);
    let mut sites = Vec::new();
    let add = |sites: &mut Vec<Site>, op: &'static str, start: usize, end: usize, to: &str| {
        let line = line_at(&starts, start);
        if line < region.from || line > region.to || source[start..end] == *to {
            return;
        }
        sites.push(Site {
            file: region.file.to_owned(),
            op,
            start,
            end,
            from: source[start..end].to_owned(),
            to: to.to_owned(),
            line,
            col: source[starts[line - 1]..start]
                .chars()
                .map(char::len_utf16)
                .sum::<usize>()
                + 1,
            why: String::new(),
        });
    };
    let in_region = |token: &Token| {
        let line = line_at(&starts, token.start);
        line >= region.from && line <= region.to
    };
    let mut words: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for token in &tokens {
        if token.kind == Kind::String && in_region(token) {
            let content = string_content(&token.text);
            if wordlike(content) && seen.insert(content.to_owned()) {
                words.push(content.to_owned());
            }
        }
    }
    for (index, token) in tokens.iter().enumerate() {
        let before = index.checked_sub(1).and_then(|k| tokens.get(k));
        let after = tokens.get(index + 1);
        if token.kind == Kind::Punct {
            if let Some((_, to)) = COMPARE.iter().find(|(from, _)| *from == token.text) {
                add(&mut sites, "compare", token.start, token.end, to);
            } else if let Some((_, to)) = LOGIC.iter().find(|(from, _)| *from == token.text) {
                add(&mut sites, "logic", token.start, token.end, to);
            } else if let Some((_, to)) = ARITHMETIC.iter().find(|(from, _)| *from == token.text)
                && ends_operand(before)
                && after.is_some()
            {
                add(&mut sites, "arithmetic", token.start, token.end, to);
            }
            continue;
        }
        if token.kind == Kind::Number {
            let text = &token.text;
            let plain = text.starts_with(|c: char| c.is_ascii_digit())
                && text.chars().all(|c| c.is_ascii_digit() || c == '.')
                && text.matches('.').count() <= 1
                && !text.ends_with('.')
                && !text.starts_with('.');
            let before_dot =
                before.is_some_and(|before| before.kind == Kind::Punct && before.text == ".");
            if plain && !before_dot {
                let to = if text == "0" {
                    "1".to_owned()
                } else if text == "1" {
                    "0".to_owned()
                } else {
                    let value: f64 = text.parse().unwrap_or(0.0);
                    js_number(value + 1.0)
                };
                add(&mut sites, "number", token.start, token.end, &to);
            }
            continue;
        }
        if token.kind == Kind::String {
            let content = string_content(&token.text);
            let module_name = before.is_some_and(|before| {
                before.text == "from"
                    || before.text == "import"
                    || (before.text == "("
                        && index >= 2
                        && ["require", "import"].contains(&tokens[index - 2].text.as_str()))
            });
            if wordlike(content) && !module_name {
                let quote = token.text.chars().next().unwrap_or('\'');
                for other in words.iter().filter(|word| word.as_str() != content).take(6) {
                    add(
                        &mut sites,
                        "word",
                        token.start,
                        token.end,
                        &format!("{quote}{other}{quote}"),
                    );
                }
            }
            continue;
        }
        if token.kind != Kind::Ident {
            continue;
        }
        if token.text == "true" || token.text == "false" {
            add(
                &mut sites,
                "boolean",
                token.start,
                token.end,
                if token.text == "true" {
                    "false"
                } else {
                    "true"
                },
            );
            continue;
        }
        if (token.text == "if" || token.text == "while")
            && after.is_some_and(|after| after.kind == Kind::Punct && after.text == "(")
        {
            let Some(after) = after else {
                continue;
            };
            let close = closer(&tokens, index + 1);
            if close == -1 || close as usize == index + 2 {
                continue;
            }
            let close = close as usize;
            let inner = &source[after.end..tokens[close].start];
            let values: &[&str] = if token.text == "if" {
                &["true", "false"]
            } else {
                &["false"]
            };
            for value in values {
                if inner.trim_matches(js_space) != *value {
                    add(
                        &mut sites,
                        "condition",
                        after.end,
                        tokens[close].start,
                        value,
                    );
                }
            }
            let mut joints = Vec::new();
            let mut depth = 0i32;
            for (k, piece) in tokens.iter().enumerate().take(close).skip(index + 2) {
                if opens(Some(piece)) {
                    depth += 1;
                } else if closes(Some(piece)) {
                    depth -= 1;
                } else if depth == 0
                    && piece.kind == Kind::Punct
                    && ["&&", "||", "??"].contains(&piece.text.as_str())
                {
                    joints.push(k);
                }
            }
            let same = joints
                .first()
                .map(|first| tokens[*first].text.clone())
                .unwrap_or_default();
            if !joints.is_empty() && joints.iter().all(|k| tokens[*k].text == same) && same != "??"
            {
                let start_of = |n: usize| {
                    if n == 0 { index + 2 } else { joints[n - 1] + 1 }
                };
                let end_of = |n: usize| {
                    if n == joints.len() {
                        close - 1
                    } else {
                        joints[n] - 1
                    }
                };
                for n in 0..=joints.len() {
                    if n == 0 {
                        add(
                            &mut sites,
                            "operand",
                            tokens[start_of(0)].start,
                            tokens[start_of(1)].start,
                            "",
                        );
                    } else {
                        add(
                            &mut sites,
                            "operand",
                            tokens[end_of(n - 1)].end,
                            tokens[end_of(n)].end,
                            "",
                        );
                    }
                }
            }
            continue;
        }
        if token.text == "throw" {
            let mut depth = 0i32;
            let mut end: isize = -1;
            for (k, piece) in tokens.iter().enumerate().skip(index + 1) {
                if opens(Some(piece)) {
                    depth += 1;
                } else if closes(Some(piece)) {
                    if depth == 0 {
                        end = tokens[k - 1].end as isize;
                        break;
                    }
                    depth -= 1;
                } else if depth == 0 && piece.kind == Kind::Punct && piece.text == ";" {
                    end = piece.end as isize;
                    break;
                } else if depth == 0 && source[token.end..piece.start].contains('\n') {
                    end = tokens[k - 1].end as isize;
                    break;
                }
            }
            let end = if end == -1 {
                tokens.last().map_or(token.end, |last| last.end)
            } else {
                end as usize
            };
            add(&mut sites, "throw", token.start, end, ";");
            if let Some(param) = first_parameter(&tokens, index) {
                add(
                    &mut sites,
                    "throw",
                    token.start,
                    end,
                    &format!("return {param};"),
                );
            }
        }
    }
    sites
}

/// The source with one site's span replaced.
pub fn apply(source: &str, site: &Site) -> String {
    format!(
        "{}{}{}",
        &source[..site.start],
        site.to,
        &source[site.end..]
    )
}

fn clip(text: &str, size: usize) -> String {
    let one = text
        .split(js_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if one.encode_utf16().count() <= size {
        return one;
    }
    let mut units = 0usize;
    let mut end = one.len();
    let mut split = false;
    for (index, c) in one.char_indices() {
        let next = units + c.len_utf16();
        if next > size - 3 {
            end = index;
            split = units < size - 3;
            break;
        }
        units = next;
    }
    let mut cut = one[..end].to_owned();
    // Upstream cuts at a UTF-16 index, which can land inside a surrogate pair;
    // the lone half it keeps is U+FFFD when written.
    if split {
        cut.push('\u{FFFD}');
    }
    let at_space = cut.rfind(' ').map_or(cut.as_str(), |at| &cut[..at]);
    let chosen = if at_space.encode_utf16().count() >= size / 2 {
        at_space
    } else {
        cut.as_str()
    };
    format!("{chosen}...")
}

/// What a reader sees: the kind, and the edit.
pub fn say(site: &Site) -> String {
    let edit = if site.to.is_empty() {
        format!("delete {}", clip(&site.from, 100))
    } else if site.op == "throw" {
        if site.to == ";" {
            format!("delete {}", clip(&site.from, 100))
        } else {
            format!("{} becomes {}", clip(&site.from, 100), site.to)
        }
    } else {
        format!("{} becomes {}", clip(&site.from, 100), clip(&site.to, 100))
    };
    format!("{}: {}", site.op, edit)
}

pub(super) fn js_number(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let abs = value.abs();
    if !(1e-6..1e21).contains(&abs) {
        let text = format!("{value:e}");
        return match text.split_once('e') {
            Some((head, tail)) if !tail.starts_with(['+', '-']) => format!("{head}e+{tail}"),
            _ => text,
        };
    }
    format!("{value}")
}

fn mulberry32(seed: u32) -> impl FnMut() -> f64 {
    let mut a = seed;
    move || {
        a = a.wrapping_add(0x6D2B_79F5);
        let mut t = a;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        ((t ^ (t >> 14)) as f64) / 4_294_967_296.0
    }
}

/// A fixed sample: the same seed picks the same defects, in the order they appear.
pub fn sample(sites: Vec<Site>, max: f64, seed: u32) -> Vec<Site> {
    if sites.len() as f64 <= max {
        return sites;
    }
    let mut random = mulberry32(seed);
    let mut order: Vec<usize> = (0..sites.len()).collect();
    for i in (1..order.len()).rev() {
        let j = (random() * (i + 1) as f64).floor() as usize;
        order.swap(i, j);
    }
    // Below the site count, so the number is a whole one that fits.
    let mut picked: Vec<usize> = order.into_iter().take(max as usize).collect();
    picked.sort_unstable();
    picked
        .into_iter()
        .map(|index| sites[index].clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_cut_inside_a_surrogate_pair_keeps_a_replacement_character() {
        assert_eq!(clip("\u{1f600}abc", 4), "\u{FFFD}...");
    }

    fn kinds(source: &str) -> Vec<String> {
        tokenize(source)
            .into_iter()
            .map(|token| {
                let kind = match token.kind {
                    Kind::Ident => "ident",
                    Kind::Punct => "punct",
                    Kind::Number => "number",
                    Kind::String => "string",
                    Kind::Template => "template",
                    Kind::Regex => "regex",
                };
                format!("{kind}:{}", token.text)
            })
            .collect()
    }

    fn said(source: &str) -> Vec<String> {
        sites_of(source, Region::default())
            .iter()
            .map(say)
            .collect()
    }

    type SiteFields = (String, String, String, usize, usize);

    /// `start` and `end` are byte offsets in this port, so they are not
    /// compared with upstream, whose offsets count UTF-16 units.
    fn site(op: &str, from: &str, to: &str, line: usize, col: usize) -> SiteFields {
        (op.to_owned(), from.to_owned(), to.to_owned(), line, col)
    }

    fn site_fields(source: &str) -> Vec<SiteFields> {
        sites_of(source, Region::default())
            .into_iter()
            .map(|site| (site.op.to_owned(), site.from, site.to, site.line, site.col))
            .collect()
    }

    #[test]
    fn whitespace_is_the_javascript_set_and_not_the_rust_one() {
        assert!(js_space('\u{feff}'));
        assert!(!js_space('\u{85}'));
        assert_eq!(clip("\u{85}a\u{feff}b", 100), "\u{85}a b");
    }

    #[test]
    fn a_condition_is_trimmed_with_the_whitespace_javascript_trims() {
        assert_eq!(said("if (true) {\n}\n"), said("if (\u{feff}true) {\n}\n"));
        assert_eq!(said("if (\u{85}true) {\n}\n").len(), 3);
    }

    #[test]
    fn an_identifier_uses_unicode_id_start_and_id_continue_like_upstream() {
        for source in [
            "const y = x\u{301} + 1;\n",
            "const y = \u{0E01}\u{0E49} + 1;\n",
        ] {
            assert_eq!(
                site_fields(source),
                vec![
                    site("arithmetic", "+", "-", 1, 14),
                    site("number", "1", "0", 1, 16),
                ],
                "{source:?}"
            );
        }
    }

    #[test]
    fn a_big_integer_literal_is_written_as_javascript_writes_it() {
        assert_eq!(
            site_fields("const n = 123456789012345678901;\n"),
            vec![site(
                "number",
                "123456789012345678901",
                "123456789012345680000",
                1,
                11
            )]
        );
    }

    #[test]
    fn an_unterminated_string_drops_its_last_character_like_upstream() {
        let source = "const a = \"ca\nconst b = \"dog\";\n";
        assert_eq!(
            site_fields(source),
            vec![
                site("word", "\"ca", "\"dog\"", 1, 11),
                site("word", "\"dog\"", "\"c\"", 2, 11),
            ]
        );
    }

    #[test]
    fn an_escaped_multibyte_character_ends_where_upstream_says() {
        let source = "const a = \"\\é\";\nconst b = \"cat\";\nconst c = \"dog\";\n";
        assert_eq!(
            site_fields(source),
            vec![
                site("word", "\"cat\"", "\"dog\"", 2, 11),
                site("word", "\"dog\"", "\"cat\"", 3, 11),
            ]
        );
    }

    #[test]
    fn a_template_with_a_quote_inside_and_a_multibyte_escape_ends_where_upstream_says() {
        let html = "const t = `<p>\n dogs'\n</p>`;\nconst n = 1;\n";
        assert_eq!(site_fields(html), vec![site("number", "1", "0", 4, 11)]);
        let template = "const t = `a\\é b`;\nconst n = 1;\n";
        assert_eq!(site_fields(template), vec![site("number", "1", "0", 2, 11)]);
    }

    #[test]
    fn a_regex_after_an_escape_ends_where_upstream_says() {
        let source = "const s = \"\\é\";\nconst r = /a\\é/g;\nconst n = 1;\n";
        assert_eq!(site_fields(source), vec![site("number", "1", "0", 3, 11)]);
    }

    #[test]
    fn an_unterminated_string_that_ends_in_a_multibyte_character_is_not_split() {
        for source in ["const a = \"\\é", "const a = \"dogsé"] {
            assert_eq!(site_fields(source), Vec::new(), "{source:?}");
        }
    }

    #[test]
    fn the_tokenizer_leaves_strings_comments_regexes_and_template_text_alone() {
        let source = [
            "// a < b && c",
            "const re = /a\\/[/]<b/g; const s = 'x < y'; const t = `${ a < b ? '>' : \"<\" } and < here`;",
            "/* if (x) throw new Error('no'); */",
            "const ok = a < b;",
            "",
        ]
        .join("\n");
        let found = kinds(&source);
        assert!(found.contains(&"regex:/a\\/[/]<b/g".to_owned()));
        assert!(found.contains(&"string:'x < y'".to_owned()));
        assert!(
            found
                .iter()
                .any(|kind| kind.starts_with("template:`${ a < b"))
        );
        assert!(!found.iter().any(|kind| kind.contains("throw")));
        assert_eq!(said(&source), vec!["compare: < becomes <="]);
    }

    #[test]
    fn a_regex_after_a_control_head_or_operator_is_not_division() {
        let pattern = "/a>b===true/";
        let parts = |source: &str| kinds(source);
        for lead in [
            "if (s) ",
            "while (s) ",
            "for (const m of s) ",
            "for await (const m of s) ",
            "with (s) ",
            "k = f(",
            "k = [",
            "k = !",
            "k = ~",
            "k = {a: ",
            "s; ",
            "{ ",
            "k = s = ",
            "k = s ?: ",
            "return ",
            "typeof ",
            "await ",
        ] {
            let found = parts(&format!("{lead}{pattern}.x;\n"));
            assert!(
                found.contains(&format!("regex:{pattern}")),
                "{lead}: {}",
                found.join(" ")
            );
        }
        for code in [
            "x.while(s) / 2 > a / 3;",
            "x?.if(s) / 2 > a / 3;",
            "f(s) / 2 > a / 3;",
            "k = s[0] / 2 > a / 3;",
            "k = s++ / 2 > a / 3;",
            "k = 4 / 2 > b / 3;",
            "k = 's' / 2 > b / 3;",
            "k = `t` / 2 > b / 3;",
        ] {
            assert!(
                !parts(code).iter().any(|found| found.starts_with("regex:")),
                "{code}"
            );
            assert!(
                said(code).contains(&"compare: > becomes >=".to_owned()),
                "{code}"
            );
        }
    }

    #[test]
    fn templates_hold_braces_backticks_strings_and_comments_and_end_where_they_end() {
        let tail = "const tail = alpha > beta;\n";
        for source in [
            "k = `x ${/{/.test(s) + `y`} z`;",
            "k = `x ${/}/.test(s) + `y`} z`;",
            "k = `x ${s.replace(/`/g, \"\") + `y`} z`;",
            "k = `x ${s.map((m) => /{/.test(m)) + `y`} z`;",
            "k = `x ${`y ${/{/.test(s)}` + `z`} w`;",
            "k = `x ${i++ / 2} y`; w = j / 3;",
            "k = `x ${'}' + `y`} z`;",
            "k = `x ${\"}\" + `y`} z`;",
            "k = `x ${'`' + `y`} z`;",
            "k = `x ${f(/* } */ `y`)} z`;",
            "k = `x ${f(/* ` */ `y`)} z`;",
            "k = `x ${f(1) // }\n + `y`} z`;",
            "k = `x ${f(1) // `\n + `y`} z`;",
            "k = `x ${a /**/ + `y`} z`;",
            "k = `x ${a /**/} y`;",
            "k = `x ${a /* c */} y`;",
            "k = `x ${a*/* } */b + `y`} z`;",
            "k = `x ${f(() => { return 1; }, `y`)} z`;",
            "k = `a \\` b`;",
            "k = `a \\${ b`;",
            "k = `<p>${esc(next).replace(/`([^`]+)`/g, '<code>$1</code>')}</p>`;",
            "k = `'${path.replace(/'/g, `'\\\\''`)}'`;",
        ] {
            let text = format!("{source}\n{tail}");
            let made: Vec<String> = tokenize(&text)
                .into_iter()
                .filter(|token| token.kind == Kind::Template)
                .map(|token| token.text)
                .collect();
            let expected = &source[source.find('`').unwrap()..=source.rfind('`').unwrap()];
            assert_eq!(made, vec![expected.to_owned()], "{source}");
            assert_eq!(
                said(&text)
                    .into_iter()
                    .filter(|edit| edit == "compare: > becomes >=")
                    .count(),
                1,
                "{source}"
            );
        }
        let made: Vec<String> = tokenize("k = `a $` + `b`;")
            .into_iter()
            .filter(|token| token.kind == Kind::Template)
            .map(|token| token.text)
            .collect();
        assert_eq!(made, vec!["`a $`", "`b`"]);
    }

    #[test]
    fn every_kind_of_edit_is_a_defect_a_person_makes_by_hand() {
        let source = [
            "import fs from 'node:fs';",
            "export function f(state, amount) {",
            "  if (state.status !== 'open' && !Number.isInteger(amount)) throw new Error('bad');",
            "  const x = -amount + 2 - state.n * 3 / 2 % 5;",
            "  while (x < 10) { x = x + 1; }",
            "  return state.status === 'open' ? 'paid' : 'open';",
            "}",
            "const g = (s, n) => { if (n) throw new TypeError('x'); };",
            "",
        ]
        .join("\n");
        let found = sites_of(
            &source,
            Region {
                file: "f.mjs",
                ..Region::default()
            },
        )
        .iter()
        .map(say)
        .collect::<Vec<_>>();
        for expected in [
            "condition: state.status !== 'open' && !Number.isInteger(amount) becomes true",
            "condition: state.status !== 'open' && !Number.isInteger(amount) becomes false",
            "operand: delete state.status !== 'open' &&",
            "operand: delete && !Number.isInteger(amount)",
            "compare: !== becomes ===",
            "logic: && becomes ||",
            "throw: delete throw new Error('bad');",
            "throw: throw new Error('bad'); becomes return state;",
            "arithmetic: + becomes -",
            "arithmetic: - becomes +",
            "arithmetic: * becomes /",
            "arithmetic: / becomes *",
            "arithmetic: % becomes *",
            "number: 2 becomes 3",
            "number: 10 becomes 11",
            "number: 1 becomes 0",
            "compare: < becomes <=",
            "condition: x < 10 becomes false",
            "compare: === becomes !==",
            "word: 'open' becomes 'paid'",
            "word: 'paid' becomes 'open'",
            "throw: throw new TypeError('x'); becomes return s;",
        ] {
            assert!(
                found.contains(&expected.to_owned()),
                "{expected}\n{}",
                found.join("\n")
            );
        }
        assert_eq!(
            found
                .iter()
                .filter(|edit| *edit == "arithmetic: - becomes +")
                .count(),
            1
        );
        assert!(!found.iter().any(|edit| edit.contains("node:fs")));
        let region = sites_of(
            &source,
            Region {
                file: "f.mjs",
                from: 6,
                to: 6,
            },
        )
        .iter()
        .map(say)
        .collect::<Vec<_>>();
        assert_eq!(
            region,
            vec![
                "compare: === becomes !==",
                "word: 'open' becomes 'paid'",
                "word: 'paid' becomes 'open'",
                "word: 'open' becomes 'paid'",
            ]
        );
    }

    #[test]
    fn a_base_prefix_with_no_digits_is_the_number_zero_as_upstream_reads_it() {
        let said = |source: &str| {
            sites_of(source, Region::default())
                .iter()
                .map(say)
                .collect::<Vec<_>>()
        };
        for source in [
            "const g = 0x + 1;\n",
            "const g = 0b + 1;\n",
            "const g = 0o + 1;\n",
        ] {
            assert!(
                said(source)
                    .iter()
                    .any(|edit| edit == "number: 0 becomes 1"),
                "{source}: {:?}",
                said(source)
            );
        }
    }

    #[test]
    fn edits_are_found_at_the_edges_of_the_language() {
        let said =
            |source: &str, region| sites_of(source, region).iter().map(say).collect::<Vec<_>>();
        let plain = said(
            "const a = true;\nconst b = false;\nconst z = 0;\nconst h = 0x1f + 1e3 + 10n + 1_000 + 2.5;\n",
            Region::default(),
        );
        assert_eq!(
            plain
                .iter()
                .filter(|edit| !edit.starts_with("arithmetic"))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                "boolean: true becomes false",
                "boolean: false becomes true",
                "number: 0 becomes 1",
                "number: 2.5 becomes 3.5",
            ]
        );
        let places: Vec<(usize, usize)> =
            sites_of("const a = true;\nconst z = 0;\n", Region::default())
                .iter()
                .map(|site| (site.line, site.col))
                .collect();
        assert_eq!(places, vec![(1, 11), (2, 11)]);
        assert_eq!(
            said(
                "const q = \"a < b\";\nconst r = x < y;\n",
                Region::default()
            ),
            vec!["compare: < becomes <="]
        );
        let chain = said(
            "if (list[i] > 0 && other[j + 1] > 0) { run(); }\n",
            Region::default(),
        );
        assert_eq!(
            chain
                .iter()
                .filter(|edit| edit.starts_with("condition") || edit.starts_with("operand"))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                "condition: list[i] > 0 && other[j + 1] > 0 becomes true",
                "condition: list[i] > 0 && other[j + 1] > 0 becomes false",
                "operand: delete list[i] > 0 &&",
                "operand: delete && other[j + 1] > 0",
            ]
        );
        let throw = said(
            "function f(state) {\n  if (a) { throw new Error('x'); log(); }\n}\n",
            Region::default(),
        );
        assert_eq!(
            throw
                .iter()
                .filter(|edit| edit.starts_with("throw"))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                "throw: delete throw new Error('x');",
                "throw: throw new Error('x'); becomes return state;",
            ]
        );
        let no_semicolon = said(
            "function f(state) {\n  throw new Error('x')",
            Region::default(),
        );
        assert_eq!(
            no_semicolon,
            vec![
                "throw: delete throw new Error('x')",
                "throw: throw new Error('x') becomes return state;",
            ]
        );
    }

    #[test]
    fn the_first_parameter_of_every_kind_of_function_is_what_a_refusal_hands_back() {
        let holder = [
            "function f(state) {",
            "  if (flag) { throw new Error(\"i\"); }",
            "  for (const item of list) { throw new Error(\"a\"); }",
            "  while (count) { throw new Error(\"b\"); }",
            "  switch (kind) { default: throw new Error(\"c\"); }",
            "  try { run(); } catch (error) { throw new Error(\"d\"); }",
            "  try { throw new Error(\"e\"); } finally { done(); }",
            "  with (scope) { throw new Error(\"f\"); }",
            "}",
            "function g({ a, b }) { throw new Error(\"g\"); }",
            "const h = (p, q) => { throw new Error(\"h\"); };",
            "const k = value => { throw new Error(\"k\"); };",
            "const l = async ({ z }) => { throw new Error(\"l\"); };",
            "function m(second) {",
            "  switch (kind) { case 1: { throw new Error(\"m\"); } }",
            "  ; { throw new Error(\"n\"); }",
            "}",
            "",
        ]
        .join("\n");
        let mut returned = Vec::new();
        for site in sites_of(&holder, Region::default()) {
            if site.op == "throw" && site.to != ";" {
                let name = site
                    .from
                    .split("Error(\"")
                    .nth(1)
                    .and_then(|rest| rest.chars().next())
                    .unwrap_or('?');
                returned.push((name, site.to));
            }
        }
        assert_eq!(
            returned,
            vec![
                ('i', "return state;".to_owned()),
                ('a', "return state;".to_owned()),
                ('b', "return state;".to_owned()),
                ('c', "return state;".to_owned()),
                ('d', "return state;".to_owned()),
                ('e', "return state;".to_owned()),
                ('f', "return state;".to_owned()),
                ('h', "return p;".to_owned()),
                ('k', "return value;".to_owned()),
                ('m', "return second;".to_owned()),
                ('n', "return second;".to_owned()),
            ]
        );
        assert_eq!(
            sites_of(&holder, Region::default())
                .iter()
                .filter(|site| site.op == "throw" && site.to == ";")
                .count(),
            13
        );
    }

    #[test]
    fn a_line_is_shown_whole_up_to_a_hundred_characters_and_cut_at_a_space() {
        let message = "the payment is more than what is still owed on this order, so the order cannot take it and nothing is changed";
        let source = format!("function pay(state) {{\n  throw new Error('{message}');\n}}\n");
        let sites = sites_of(&source, Region::default());
        let deleted = say(sites
            .iter()
            .find(|site| site.op == "throw" && site.to == ";")
            .expect("delete"));
        assert!(deleted.ends_with("..."), "{deleted}");
        let clipped = deleted
            .trim_start_matches("throw: delete ")
            .trim_end_matches("...");
        let full = format!("throw new Error('{message}');");
        assert!(full.starts_with(clipped));
        assert!(full[clipped.len()..].starts_with(char::is_whitespace));
        assert!(clipped.len() >= 50 && clipped.len() <= 97);
        let returned = say(sites
            .iter()
            .find(|site| site.op == "throw" && site.to != ";")
            .expect("return"));
        assert!(
            returned.ends_with("... becomes return state;"),
            "{returned}"
        );
    }

    #[test]
    fn apply_replaces_one_span_and_sample_picks_the_same_defects_for_a_seed() {
        let source = "if (a < b) return 'open';\n";
        let site = sites_of(source, Region::default())
            .into_iter()
            .find(|site| site.op == "compare")
            .expect("compare");
        assert_eq!(apply(source, &site), "if (a <= b) return 'open';\n");
        assert_eq!(source, "if (a < b) return 'open';\n");
        let many = |count: usize| {
            (0..count)
                .map(|index| Site {
                    file: String::new(),
                    op: "compare",
                    start: index,
                    end: index,
                    from: String::new(),
                    to: String::new(),
                    line: index + 1,
                    col: 1,
                    why: String::new(),
                })
                .collect::<Vec<_>>()
        };
        let picked = |sites: Vec<Site>, max: usize, seed| -> Vec<usize> {
            sample(sites, max as f64, seed)
                .into_iter()
                .map(|site| site.line - 1)
                .collect()
        };
        assert_eq!(picked(many(40), 100, 1).len(), 40);
        assert_eq!(picked(many(40), 7, 1), picked(many(40), 7, 1));
        assert_ne!(picked(many(40), 7, 1), picked(many(40), 7, 2));
        assert_eq!(picked(many(20), 5, 1), vec![3, 6, 11, 13, 18]);
        assert_eq!(picked(many(20), 5, 2), vec![0, 2, 8, 12, 13]);
        assert_eq!(picked(many(20), 5, 0), vec![1, 3, 10, 11, 12]);
        // 5000000000 >>> 0 === 705032704, upstream sample for 20 sites.
        assert_eq!(picked(many(20), 5, 705_032_704), vec![4, 7, 8, 15, 16]);
    }
}
