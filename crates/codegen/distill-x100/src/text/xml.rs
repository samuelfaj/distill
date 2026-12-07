// Modified for Distill by Samuel Fajreldines, 2026.
//! Android resource XML: the scanner, the string entries and the reading a
//! person sees (upstream `lib/xml.mjs`).

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

use super::structured::{line_at, line_starts};

pub(crate) const ANDROID_PROBLEMS: &[(&str, &str)] = &[
    (
        "apostrophe",
        "an apostrophe is not escaped. Android's string guide asks for \\' or double quotes around the whole string",
    ),
    (
        "quote",
        "a double quote is not escaped, so Android drops it from the text. Write \\\"",
    ),
];

pub(crate) fn android_problem_message(problem: &str) -> &'static str {
    ANDROID_PROBLEMS
        .iter()
        .find(|(key, _)| *key == problem)
        .map_or("", |(_, message)| *message)
}

#[derive(Debug)]
struct XmlError {
    message: String,
    at: usize,
}

impl XmlError {
    fn new(message: impl Into<String>, at: usize) -> Self {
        Self {
            message: message.into(),
            at,
        }
    }
}

#[derive(Clone)]
struct TextPart {
    text: String,
    at: usize,
}

struct Frame {
    name: String,
    at: usize,
    texts: Option<usize>,
    owns: bool,
    attrs: HashMap<String, String>,
    inner: usize,
    index: usize,
    children: usize,
}

#[derive(Clone)]
pub(crate) struct RawProblem {
    pub problem: &'static str,
    pub at: usize,
    pub string: String,
}

struct RawEntry {
    key: String,
    start: usize,
    end: usize,
    locked: bool,
}

fn character(code: u32) -> String {
    if code > 0 && code <= 0x10ffff && !(0xd800..=0xdfff).contains(&code) {
        char::from_u32(code).map_or(" ".to_owned(), |c| c.to_string())
    } else {
        " ".to_owned()
    }
}

fn is_xml_character(code: u32) -> bool {
    code == 9
        || code == 10
        || code == 13
        || (0x20..=0xd7ff).contains(&code)
        || (0xe000..=0xfffd).contains(&code)
        || (0x10000..=0x10ffff).contains(&code)
}

fn is_space(c: Option<char>) -> bool {
    matches!(c, Some(' ' | '\t' | '\n' | '\r'))
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':' || c as u32 >= 128
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-' || c == '.'
}

fn char_at(source: &str, at: usize) -> Option<char> {
    source.get(at..)?.chars().next()
}

fn read_name(source: &str, at: usize, what: &str) -> Result<usize, XmlError> {
    let Some(first) = char_at(source, at) else {
        return Err(XmlError::new(format!("Expected the name of {what}"), at));
    };
    if !is_name_start(first) {
        return Err(XmlError::new(format!("Expected the name of {what}"), at));
    }
    let mut end = at + first.len_utf8();
    while let Some(c) = char_at(source, end) {
        if !is_name_char(c) {
            break;
        }
        end += c.len_utf8();
    }
    Ok(end)
}

fn skip_doctype(source: &str, open: usize) -> Result<usize, XmlError> {
    if !source[open..].starts_with("<!DOCTYPE") {
        return Err(XmlError::new("Unexpected \"<!\"", open));
    }
    let mut i = open + 9;
    while i < source.len() {
        let c = char_at(source, i).unwrap();
        if c == '>' {
            return Ok(i + 1);
        }
        if c == '"' || c == '\'' || c == '[' {
            let close_char = if c == '[' { ']' } else { c };
            let Some(close) = source[i + 1..].find(close_char).map(|at| i + 1 + at) else {
                break;
            };
            i = close;
        }
        i += c.len_utf8();
    }
    Err(XmlError::new("The DOCTYPE is never closed", open))
}

fn unentity(text: &str) -> String {
    static ENTITY: OnceLock<Regex> = OnceLock::new();
    ENTITY
        .get_or_init(|| {
            Regex::new(r"&(?:#((?-u:\d){1,7})|#[xX]([0-9a-fA-F]{1,6})|(amp|lt|gt|quot|apos));")
                .unwrap()
        })
        .replace_all(text, |caps: &regex::Captures<'_>| {
            if let Some(named) = caps.get(3) {
                return match named.as_str() {
                    "amp" => "&".to_owned(),
                    "lt" => "<".to_owned(),
                    "gt" => ">".to_owned(),
                    "quot" => "\"".to_owned(),
                    _ => "'".to_owned(),
                };
            }
            let code = caps
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .or_else(|| {
                    caps.get(2)
                        .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
                })
                .unwrap_or(0);
            character(code)
        })
        .into_owned()
}

/// What a reader of the app sees in a string: entities, backslash escapes and
/// CDATA wrappers written out, and white space collapsed outside quotes.
pub(crate) fn android_reading(raw: &str) -> String {
    let mut decoded = String::new();
    let mut at = 0usize;
    loop {
        let Some(open) = raw[at..].find("<![CDATA[").map(|index| at + index) else {
            break;
        };
        let Some(close) = raw[open + 9..].find("]]>").map(|index| open + 9 + index) else {
            break;
        };
        decoded.push_str(&unentity(&raw[at..open]));
        decoded.push_str(&raw[open + 9..close]);
        at = close + 3;
    }
    decoded.push_str(&unentity(&raw[at..]));

    let chars: Vec<char> = decoded.chars().collect();
    let mut out = String::new();
    let mut quoted = false;
    let mut gap = false;
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            let unicode = if next == 'u' && i + 6 <= chars.len() {
                let digits: String = chars[i + 2..i + 6].iter().collect();
                if digits.chars().all(|c| c.is_ascii_hexdigit()) {
                    u32::from_str_radix(&digits, 16).ok()
                } else {
                    None
                }
            } else {
                None
            };
            let piece = match unicode {
                Some(code) => character(code),
                None if next == 'n' => "\n".to_owned(),
                None if next == 't' => "\t".to_owned(),
                None => next.to_string(),
            };
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push_str(&piece);
            i += if unicode.is_some() { 5 } else { 1 };
        } else if ch == '"' {
            quoted = !quoted;
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(ch);
        } else if !quoted && ch.is_whitespace() {
            gap = true;
        } else {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(ch);
        }
        i += 1;
    }
    out
}

fn android_problems(texts: &[TextPart]) -> Vec<RawProblem> {
    let whole: String = texts.iter().map(|part| part.text.as_str()).collect();
    let whole = whole.trim().to_owned();
    if whole.chars().count() > 1 && whole.starts_with('"') && whole.ends_with('"') {
        return Vec::new();
    }
    let mut found: Vec<(char, usize)> = Vec::new();
    for part in texts {
        let chars: Vec<(usize, char)> = part.text.char_indices().collect();
        let mut k = 0usize;
        while k < chars.len() {
            let (offset, ch) = chars[k];
            if ch == '\\' {
                k += 2;
                continue;
            }
            if (ch == '\'' || ch == '"') && !found.iter().any(|(seen, _)| *seen == ch) {
                found.push((ch, part.at + offset));
            }
            k += 1;
        }
    }
    found
        .into_iter()
        .map(|(ch, at)| RawProblem {
            problem: if ch == '\'' { "apostrophe" } else { "quote" },
            at,
            string: whole.clone(),
        })
        .collect()
}

fn android_entry(frame: &Frame, parent: Option<&Frame>, inner_end: usize) -> Option<RawEntry> {
    let is_string = frame.name == "string";
    let owner = if is_string { frame } else { parent? };
    let name = owner.attrs.get("name")?;
    let key = if is_string {
        name.clone()
    } else {
        let selector = if parent.is_some_and(|parent| parent.name == "plurals") {
            frame
                .attrs
                .get("quantity")
                .cloned()
                .unwrap_or_else(|| frame.index.to_string())
        } else {
            frame.index.to_string()
        };
        format!("{name}[{selector}]")
    };
    let translatable = |frame: &Frame| {
        frame
            .attrs
            .get("translatable")
            .is_some_and(|v| v == "false")
    };
    Some(RawEntry {
        key,
        start: frame.inner,
        end: inner_end,
        locked: translatable(owner) || translatable(frame),
    })
}

struct Scanner<'a> {
    source: &'a str,
    arena: Vec<Vec<TextPart>>,
    android: Vec<RawProblem>,
    entries: Vec<RawEntry>,
    stack: Vec<Frame>,
    root: Option<String>,
    root_closed: bool,
    any_entity: bool,
    allowed: Vec<String>,
}

impl Scanner<'_> {
    fn references(&self, text: &str, from: usize) -> Result<(), XmlError> {
        if !text.contains('&') {
            return Ok(());
        }
        let bytes = text.as_bytes();
        for (index, byte) in bytes.iter().enumerate() {
            if *byte != b'&' {
                continue;
            }
            if !valid_reference(&text[index + 1..]) {
                return Err(XmlError::new("A bare \"&\" (write &amp;)", from + index));
            }
        }
        static REFERENCE: OnceLock<Regex> = OnceLock::new();
        let reference = REFERENCE.get_or_init(|| {
            Regex::new(r"&(?:([A-Za-z_][A-Za-z0-9_.-]*)|#(x[0-9A-Fa-f]+|(?-u:\d)+));").unwrap()
        });
        for caps in reference.captures_iter(text) {
            if let Some(numeric) = caps.get(2) {
                let code = if numeric.as_str().starts_with('x') {
                    u32::from_str_radix(&numeric.as_str()[1..], 16).ok()
                } else {
                    numeric.as_str().parse::<u32>().ok()
                }
                .unwrap_or(0);
                if !is_xml_character(code) {
                    return Err(XmlError::new(
                        format!("&#{}; is not a character XML allows", numeric.as_str()),
                        from + caps.get(0).unwrap().start(),
                    ));
                }
            } else if let Some(named) = caps.get(1)
                && !self.any_entity
                && !self.allowed.iter().any(|name| name == named.as_str())
            {
                return Err(XmlError::new(
                    format!(
                        "The entity &{}; is not defined. XML defines only &amp; &lt; &gt; &quot; and &apos;. Write the character itself or a number such as &#160;",
                        named.as_str()
                    ),
                    from + caps.get(0).unwrap().start(),
                ));
            }
        }
        Ok(())
    }

    fn text(&mut self, from: usize, to: usize) -> Result<(), XmlError> {
        if from == to {
            return Ok(());
        }
        let chunk = &self.source[from..to];
        if self.stack.is_empty() {
            if let Some(offset) = chunk.find(|c: char| !c.is_whitespace()) {
                return Err(XmlError::new(
                    "Text outside the root element",
                    from + offset,
                ));
            }
            return Ok(());
        }
        self.references(chunk, from)?;
        if let Some(end) = chunk.find("]]>") {
            return Err(XmlError::new("\"]]>\" is not allowed in text", from + end));
        }
        let id = self.stack.last().unwrap().texts;
        if let Some(id) = id {
            self.arena[id].push(TextPart {
                text: chunk.to_owned(),
                at: from,
            });
        }
        Ok(())
    }

    fn scan(mut self) -> Result<(String, Vec<RawProblem>, Vec<RawEntry>), XmlError> {
        static CONTROL: OnceLock<Regex> = OnceLock::new();
        static DECLARATION: OnceLock<Regex> = OnceLock::new();
        static DOCTYPE_ENTITY: OnceLock<Regex> = OnceLock::new();
        static DOCTYPE_EXTERNAL: OnceLock<Regex> = OnceLock::new();
        let declaration_re = DECLARATION.get_or_init(|| {
            Regex::new(
                r#"^<\?xml[ \t\r\n]+version[ \t\r\n]*=[ \t\r\n]*(?:"1\.[0-9]*"|'1\.[0-9]*')(?:[ \t\r\n]+encoding[ \t\r\n]*=[ \t\r\n]*(?:"[A-Za-z][A-Za-z0-9_.-]*"|'[A-Za-z][A-Za-z0-9_.-]*'))?(?:[ \t\r\n]+standalone[ \t\r\n]*=[ \t\r\n]*(?:"(?:yes|no)"|'(?:yes|no)'))?[ \t\r\n]*\?>$"#,
            )
            .unwrap()
        });
        let entity = DOCTYPE_ENTITY.get_or_init(|| Regex::new(r"<!ENTITY\s+([^\s%]+)").unwrap());
        let external = DOCTYPE_EXTERNAL
            .get_or_init(|| Regex::new(r"(?-u:\b)(?:PUBLIC|SYSTEM)(?-u:\b)").unwrap());
        let source = self.source;
        let control = CONTROL.get_or_init(|| {
            Regex::new("[\u{0}-\u{8}\u{b}\u{c}\u{e}-\u{1f}\u{fffe}\u{ffff}]").unwrap()
        });
        if let Some(found) = control.find(source) {
            let code = source[found.start()..].chars().next().unwrap() as u32;
            return Err(XmlError::new(
                format!("The control character U+{code:04X} is not allowed in XML"),
                found.start(),
            ));
        }
        let length = source.len();
        let start = if source.starts_with('\u{feff}') { 3 } else { 0 };
        let mut i = start;
        while i < length {
            let Some(open) = source[i..].find('<').map(|at| i + at) else {
                self.text(i, length)?;
                break;
            };
            self.text(i, open)?;
            if source[open..].starts_with("<!--") {
                let Some(close) = source[open + 4..].find("-->").map(|at| open + 4 + at) else {
                    return Err(XmlError::new("A comment is never closed", open));
                };
                let body = &source[open + 4..close];
                if body.contains("--") || body.ends_with('-') {
                    return Err(XmlError::new(
                        "A comment contains \"--\", which XML does not allow",
                        open,
                    ));
                }
                i = close + 3;
            } else if source[open..].starts_with("<![CDATA[") {
                if self.stack.is_empty() {
                    return Err(XmlError::new(
                        "A CDATA section outside the root element",
                        open,
                    ));
                }
                let Some(close) = source[open + 9..].find("]]>").map(|at| open + 9 + at) else {
                    return Err(XmlError::new("A CDATA section is never closed", open));
                };
                i = close + 3;
            } else if source[open..].starts_with("<?") {
                let name_end = read_name(source, open + 2, "a processing instruction")?;
                let declaration = source[open + 2..name_end].eq_ignore_ascii_case("xml");
                if declaration && open != start {
                    return Err(XmlError::new(
                        "The XML declaration must be at the very start of the file",
                        open,
                    ));
                }
                if !is_space(char_at(source, name_end)) && !source[name_end..].starts_with("?>") {
                    return Err(XmlError::new(
                        "The name of a processing instruction must be followed by a space",
                        open,
                    ));
                }
                let Some(close) = source[name_end..].find("?>").map(|at| name_end + at) else {
                    return Err(XmlError::new(
                        "A processing instruction is never closed",
                        open,
                    ));
                };
                if declaration && !declaration_re.is_match(&source[open..close + 2]) {
                    return Err(XmlError::new(
                        "The XML declaration is malformed. Write <?xml version=\"1.0\" encoding=\"utf-8\"?>",
                        open,
                    ));
                }
                i = close + 2;
            } else if source[open..].starts_with("<!") {
                let end = skip_doctype(source, open)?;
                let doctype = &source[open..end];
                if external.is_match(doctype) {
                    self.any_entity = true;
                }
                for caps in entity.captures_iter(doctype) {
                    self.allowed.push(caps.get(1).unwrap().as_str().to_owned());
                }
                i = end;
            } else if source[open + 1..].starts_with('/') {
                let mut end = read_name(source, open + 2, "a closing tag")?;
                let name = &source[open + 2..end];
                while is_space(char_at(source, end)) {
                    end += 1;
                }
                if char_at(source, end) != Some('>') {
                    return Err(XmlError::new(
                        format!("The closing tag </{name}> is malformed"),
                        open,
                    ));
                }
                let Some(top) = self.stack.pop() else {
                    return Err(XmlError::new(format!("</{name}> has no opening tag"), open));
                };
                if top.name != name {
                    return Err(XmlError::new(
                        format!("</{name}> closes <{}>, which is still open", top.name),
                        open,
                    ));
                }
                if top.owns {
                    if let Some(id) = top.texts {
                        self.android.extend(android_problems(&self.arena[id]));
                    }
                    if let Some(entry) = android_entry(&top, self.stack.last(), open) {
                        self.entries.push(entry);
                    }
                }
                if self.stack.is_empty() {
                    self.root_closed = true;
                }
                i = end + 1;
            } else {
                let Some(first) = char_at(source, open + 1) else {
                    return Err(XmlError::new(
                        "A \"<\" that does not start a tag. Write &lt; for a less-than sign",
                        open,
                    ));
                };
                if !is_name_start(first) {
                    return Err(XmlError::new(
                        "A \"<\" that does not start a tag. Write &lt; for a less-than sign",
                        open,
                    ));
                }
                let mut end = read_name(source, open + 1, "a tag")?;
                let name = source[open + 1..end].to_owned();
                if self.stack.is_empty() {
                    if self.root_closed {
                        return Err(XmlError::new("More than one root element", open));
                    }
                    self.root = Some(name.clone());
                }
                let mut self_closing = false;
                let mut attributes: Vec<String> = Vec::new();
                let mut attrs: HashMap<String, String> = HashMap::new();
                loop {
                    let gap_start = end;
                    while is_space(char_at(source, end)) {
                        end += 1;
                    }
                    match char_at(source, end) {
                        Some('>') => {
                            end += 1;
                            break;
                        }
                        Some('/') if source[end + 1..].starts_with('>') => {
                            self_closing = true;
                            end += 2;
                            break;
                        }
                        _ => {}
                    }
                    if end >= length {
                        return Err(XmlError::new(format!("<{name}> is never closed"), open));
                    }
                    if end == gap_start {
                        return Err(XmlError::new(
                            format!("Attributes of <{name}> must follow a space"),
                            end,
                        ));
                    }
                    let attribute_end = read_name(source, end, "an attribute")?;
                    let attribute = source[end..attribute_end].to_owned();
                    if attributes.contains(&attribute) {
                        return Err(XmlError::new(
                            format!("The attribute {attribute} appears twice in <{name}>"),
                            end,
                        ));
                    }
                    attributes.push(attribute.clone());
                    end = attribute_end;
                    while is_space(char_at(source, end)) {
                        end += 1;
                    }
                    if char_at(source, end) != Some('=') {
                        return Err(XmlError::new(
                            format!("The attribute {attribute} has no value"),
                            end,
                        ));
                    }
                    end += 1;
                    while is_space(char_at(source, end)) {
                        end += 1;
                    }
                    let quote = char_at(source, end);
                    if quote != Some('"') && quote != Some('\'') {
                        return Err(XmlError::new(
                            format!("The value of {attribute} must be in quotes"),
                            end,
                        ));
                    }
                    let quote_char = quote.unwrap();
                    let Some(close) = source[end + 1..].find(quote_char).map(|at| end + 1 + at)
                    else {
                        return Err(XmlError::new(
                            format!("The value of {attribute} is never closed"),
                            end,
                        ));
                    };
                    let value = &source[end + 1..close];
                    if value.contains('<') {
                        return Err(XmlError::new(
                            format!("The value of {attribute} contains \"<\". Write &lt;"),
                            end,
                        ));
                    }
                    self.references(value, end + 1)?;
                    attrs.insert(attribute, value.to_owned());
                    end = close + 1;
                }
                let index = if let Some(parent) = self.stack.last_mut() {
                    let index = parent.children;
                    parent.children += 1;
                    index
                } else {
                    0
                };
                if self_closing {
                    if self.stack.is_empty() {
                        self.root_closed = true;
                    }
                } else {
                    let parent_texts = self.stack.last().and_then(|frame| frame.texts);
                    let parent_name = self.stack.last().map(|frame| frame.name.clone());
                    let starts = {
                        if self.root.as_deref() != Some("resources") {
                            false
                        } else if name == "string" {
                            self.stack.len() == 1
                        } else {
                            name == "item"
                                && self.stack.len() == 2
                                && parent_name.as_deref().is_some_and(|parent| {
                                    parent == "plurals" || parent == "string-array"
                                })
                        }
                    };
                    let owns = parent_texts.is_none() && starts;
                    let texts = parent_texts.or_else(|| {
                        if owns {
                            self.arena.push(Vec::new());
                            Some(self.arena.len() - 1)
                        } else {
                            None
                        }
                    });
                    self.stack.push(Frame {
                        name,
                        at: open,
                        texts,
                        owns,
                        attrs,
                        inner: end,
                        index,
                        children: 0,
                    });
                }
                i = end;
            }
        }
        if let Some(top) = self.stack.last() {
            return Err(XmlError::new(
                format!("<{}> is never closed", top.name),
                top.at,
            ));
        }
        let Some(root) = self.root else {
            return Err(XmlError::new("There is no root element", 0));
        };
        Ok((root, self.android, self.entries))
    }
}

fn valid_reference(rest: &str) -> bool {
    let mut chars = rest.char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return false;
    };
    if first == '#' {
        let mut body = rest[1..].chars().peekable();
        let mut hex = false;
        if let Some(&'x') = body.peek() {
            hex = true;
            body.next();
        }
        let mut digits = 0usize;
        let mut closed = false;
        for c in body {
            if c == ';' {
                closed = digits > 0;
                break;
            }
            if (hex && c.is_ascii_hexdigit()) || (!hex && c.is_ascii_digit()) {
                digits += 1;
            } else {
                return false;
            }
        }
        return closed;
    }
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    for (_, c) in chars {
        if c == ';' {
            return true;
        }
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-') {
            return false;
        }
    }
    false
}

fn scan(source: &str) -> Result<(String, Vec<RawProblem>, Vec<RawEntry>), XmlError> {
    let allowed = ["amp", "lt", "gt", "quot", "apos"]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    Scanner {
        source,
        arena: Vec::new(),
        android: Vec::new(),
        entries: Vec::new(),
        stack: Vec::new(),
        root: None,
        root_closed: false,
        any_entity: false,
        allowed,
    }
    .scan()
}

#[derive(Debug)]
pub(crate) struct AndroidProblem {
    pub problem: &'static str,
    pub string: String,
    pub line: usize,
}

pub(crate) struct XmlInspection {
    pub error: Option<(String, usize)>,
    pub android: Vec<AndroidProblem>,
}

pub(crate) struct AndroidEntry {
    pub key: String,
    pub value: String,
    pub text: String,
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub locked: bool,
}

pub(crate) fn inspect_xml(source: &str) -> XmlInspection {
    match scan(source) {
        Ok((_root, android, _)) => {
            let starts = line_starts(source);
            XmlInspection {
                error: None,
                android: android
                    .into_iter()
                    .map(|problem| AndroidProblem {
                        problem: problem.problem,
                        string: problem.string,
                        line: line_at(&starts, problem.at),
                    })
                    .collect(),
            }
        }
        Err(error) => XmlInspection {
            error: Some((error.message, line_at(&line_starts(source), error.at))),
            android: Vec::new(),
        },
    }
}

pub(crate) fn android_entries(source: &str) -> Result<Vec<AndroidEntry>, String> {
    let (_, _, entries) = scan(source).map_err(|error| {
        format!(
            "{} at line {}",
            error.message,
            line_at(&line_starts(source), error.at)
        )
    })?;
    let starts = line_starts(source);
    Ok(entries
        .into_iter()
        .map(|entry| {
            let value = source[entry.start..entry.end].to_owned();
            AndroidEntry {
                text: android_reading(&value),
                key: entry.key,
                value,
                line: line_at(&starts, entry.start),
                start: entry.start,
                end: entry.end,
                locked: entry.locked,
            }
        })
        .collect())
}

pub(crate) fn is_android_resources(source: &str, file: Option<&str>) -> bool {
    static PATH: OnceLock<Regex> = OnceLock::new();
    static HINT: OnceLock<Regex> = OnceLock::new();
    let path = PATH.get_or_init(|| {
        Regex::new(r"(?:^|[\\/])values(?:-[A-Za-z0-9_+-]+)?[\\/][^\\/]+$").unwrap()
    });
    if file.is_some_and(|file| path.is_match(file)) {
        return true;
    }
    HINT.get_or_init(|| {
        Regex::new(
            r#"xmlns:(?:xliff|tools)=|<plurals(?-u:\b)|<string-array(?-u:\b)|(?-u:\b)translatable="|@string/|\\'"#,
        )
        .unwrap()
    })
    .is_match(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANDROID: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<resources>
    <string name="hello">Hello there</string>
    <string name="farewell" translatable="false">Bye</string>
    <plurals name="apples">
        <item quantity="one">One apple</item>
        <item quantity="other">Many apples</item>
    </plurals>
    <string-array name="colors">
        <item>Red</item>
        <item>Blue</item>
    </string-array>
</resources>
"#;

    #[test]
    fn android_entries_keep_raw_values_and_keys() {
        let entries = android_entries(ANDROID).unwrap();
        let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "hello",
                "farewell",
                "apples[one]",
                "apples[other]",
                "colors[0]",
                "colors[1]"
            ]
        );
        assert_eq!(entries[0].value, "Hello there");
        assert_eq!(entries[0].text, "Hello there");
        assert!(!entries[0].locked);
        assert!(entries[1].locked);
    }

    #[test]
    fn android_reading_collapses_unquoted_space_and_keeps_escapes() {
        assert_eq!(android_reading("\n    Hello\n    there "), "Hello there");
        assert_eq!(android_reading("Hello\\nnext"), "Hello\nnext");
        assert_eq!(android_reading("\"  kept  \""), "\"  kept  \"");
        assert_eq!(android_reading("&amp; &#65;"), "& A");
    }

    #[test]
    fn an_unescaped_apostrophe_is_reported() {
        let inspection =
            inspect_xml("<resources><string name=\"a\">It's here</string></resources>");
        assert!(inspection.error.is_none());
        assert_eq!(inspection.android.len(), 1);
        assert_eq!(inspection.android[0].problem, "apostrophe");
        assert_eq!(inspection.android[0].line, 1);
    }

    #[test]
    fn broken_xml_reports_a_line() {
        let inspection = inspect_xml("<resources>\n<string name=\"a\">x</string>\n");
        let (message, line) = inspection.error.unwrap();
        assert!(message.contains("never closed"), "{message}");
        assert_eq!(line, 1);
    }

    #[test]
    fn an_entity_name_is_matched_whole() {
        let inspection =
            inspect_xml("<!DOCTYPE r [<!ENTITY PUBLICATION \"x\">]><r>&undefined;</r>");
        let (message, _) = inspection.error.expect("an undefined entity is refused");
        assert!(message.contains("&undefined;"), "{message}");
    }

    #[test]
    fn a_doctype_with_a_multibyte_character_does_not_panic() {
        let inspection = inspect_xml("<!DOCTYPE é><r/>");
        assert!(inspection.error.is_none());
    }

    #[test]
    fn a_closing_tag_inside_a_string_is_not_its_own_entry() {
        let entries =
            android_entries("<resources><string name=\"a\">Hi <b>there</b></string></resources>")
                .unwrap();
        let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, vec!["a"]);
    }

    #[test]
    fn an_uppercase_x_reference_is_a_bare_ampersand() {
        let inspection = inspect_xml("<resources><string name=\"a\">&#X41;</string></resources>");
        let (message, _) = inspection.error.unwrap();
        assert!(message.contains("bare \"&\""), "{message}");
        let lowercase = inspect_xml("<resources><string name=\"a\">&#x41;</string></resources>");
        assert!(lowercase.error.is_none());
    }
}
