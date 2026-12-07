// Modified for Distill by Samuel Fajreldines, 2026.
//! JSON and JSON-with-comments string parsing (upstream `lib/json-source.mjs`).

use std::sync::OnceLock;

use regex::Regex;

const MAX_DEPTH: usize = 100;
const MESSAGE_KEYS: &[&str] = &["defaultMessage", "message"];
const NOTE_KEYS: &[&str] = &[
    "description",
    "desc",
    "comment",
    "comments",
    "note",
    "notes",
    "context",
    "meaning",
    "example",
    "examples",
    "placeholders",
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    Key(String),
    Index(usize),
}

impl Part {
    fn text(&self) -> String {
        match self {
            Part::Key(key) => key.clone(),
            Part::Index(index) => index.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct JsonString {
    pub path: Vec<Part>,
    pub name: Option<String>,
    pub meta: bool,
    pub value: String,
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

fn catalog_language(strings: &[JsonString]) -> Option<String> {
    let language = strings.iter().find(|s| {
        s.path.len() == 1 && matches!(&s.path[0], Part::Key(key) if key == "sourceLanguage")
    })?;
    let has_strings = strings
        .iter()
        .any(|s| matches!(s.path.first(), Some(Part::Key(key)) if key == "strings"));
    has_strings.then(|| language.value.clone())
}

fn catalog_name(path: &[Part], language: &str) -> Option<String> {
    if path.len() < 4 {
        return None;
    }
    let root = &path[0];
    let key = &path[1];
    let localizations = &path[2];
    let lang = &path[3];
    let key_text = match key {
        Part::Key(key) => key,
        Part::Index(_) => return None,
    };
    if *root != Part::Key("strings".to_owned())
        || *localizations != Part::Key("localizations".to_owned())
        || *lang != Part::Key(language.to_owned())
    {
        return None;
    }
    let rest = &path[4..];
    if rest.len() < 2 {
        return None;
    }
    let leaf = &rest[rest.len() - 2..];
    if leaf[0] != Part::Key("stringUnit".to_owned()) || leaf[1] != Part::Key("value".to_owned()) {
        return None;
    }
    let where_: Vec<String> = rest[..rest.len() - 2]
        .iter()
        .filter(|part| **part != Part::Key("variations".to_owned()))
        .map(Part::text)
        .collect();
    Some(if where_.is_empty() {
        key_text.clone()
    } else {
        format!("{key_text}[{}]", where_.join("."))
    })
}

/// The note `strings` prints for an Xcode catalog whose source language has no entries.
pub(crate) fn catalog_note(strings: &[JsonString]) -> Option<String> {
    let language = catalog_language(strings)?;
    Some(format!(
        "this is an Xcode string catalog, and no string in it has a \"{language}\" entry. When a key has no \"{language}\" entry, the key is the text. A key can only change together with the code that uses it, so the tool leaves keys alone"
    ))
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

fn path_json(path: &[Part]) -> String {
    let parts: Vec<String> = path
        .iter()
        .map(|part| match part {
            Part::Key(key) => json_string(key),
            Part::Index(index) => index.to_string(),
        })
        .collect();
    format!("[{}]", parts.join(","))
}

fn mark_metadata(strings: &mut [JsonString]) {
    let language = catalog_language(strings);
    if let Some(language) = language {
        for entry in strings.iter_mut() {
            entry.name = catalog_name(&entry.path, &language);
            entry.meta = entry.name.is_none();
        }
        return;
    }
    let mut descriptors: Vec<String> = Vec::new();
    for entry in strings.iter() {
        if let Some(Part::Key(last)) = entry.path.last()
            && MESSAGE_KEYS.contains(&last.as_str())
        {
            let descriptor = path_json(&entry.path[..entry.path.len() - 1]);
            if !descriptors.contains(&descriptor) {
                descriptors.push(descriptor);
            }
        }
    }
    for entry in strings.iter_mut() {
        let arb = entry
            .path
            .iter()
            .any(|part| matches!(part, Part::Key(key) if key.starts_with('@')));
        let note = entry.path.iter().enumerate().any(|(index, part)| {
            matches!(part, Part::Key(key) if NOTE_KEYS.contains(&key.as_str()))
                && descriptors.contains(&path_json(&entry.path[..index]))
        });
        entry.meta = arb || note;
    }
}

/// Decodes a complete JSON string literal. A lone surrogate escape becomes
/// U+FFFD because a Rust string cannot hold it; `JSON.parse` keeps the lone
/// code unit instead.
fn decode_json_string(literal: &str) -> Option<String> {
    let inner = literal.strip_prefix('"')?.strip_suffix('"')?;
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::with_capacity(inner.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c != '\\' {
            if (c as u32) < 0x20 {
                return None;
            }
            out.push(c);
            continue;
        }
        let escape = *chars.get(i)?;
        i += 1;
        match escape {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let high = hex4(&chars, i)?;
                i += 4;
                if (0xdc00..=0xdfff).contains(&high) {
                    out.push('\u{fffd}');
                } else if (0xd800..=0xdbff).contains(&high) {
                    let pair = if chars.get(i) == Some(&'\\') && chars.get(i + 1) == Some(&'u') {
                        hex4(&chars, i + 2).filter(|low| (0xdc00..=0xdfff).contains(low))
                    } else {
                        None
                    };
                    match pair.and_then(|low| {
                        let code = 0x10000 + (((high - 0xd800) << 10) | (low - 0xdc00));
                        char::from_u32(code)
                    }) {
                        Some(c) => {
                            i += 6;
                            out.push(c);
                        }
                        None => out.push('\u{fffd}'),
                    }
                } else {
                    out.push(char::from_u32(high)?);
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn hex4(chars: &[char], at: usize) -> Option<u32> {
    let mut value = 0u32;
    for offset in 0..4 {
        value = value * 16 + chars.get(at + offset)?.to_digit(16)?;
    }
    Some(value)
}

struct Parser<'a> {
    source: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.pos).copied()
    }

    fn fail<T>(&self, message: &str, at: usize) -> Result<T, String> {
        let at = at.min(self.source.len());
        let before = &self.source[..at];
        let line = before.split('\n').count();
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        let column = self.source[line_start..at].encode_utf16().count() + 1;
        Err(format!("{message} at line {line}, column {column}"))
    }

    fn skip_space(&mut self) -> Result<(), String> {
        loop {
            match self.peek() {
                Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') => self.pos += 1,
                Some(0xef) if self.source[self.pos..].starts_with('\u{feff}') => {
                    self.pos += '\u{feff}'.len_utf8();
                }
                Some(b'/') if self.source.as_bytes().get(self.pos + 1) == Some(&b'/') => {
                    while self.pos < self.source.len() && self.peek() != Some(b'\n') {
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.source.as_bytes().get(self.pos + 1) == Some(&b'*') => {
                    let Some(end) = self.source[self.pos + 2..].find("*/") else {
                        return self.fail("Unterminated comment", self.pos);
                    };
                    self.pos += 2 + end + 2;
                }
                _ => return Ok(()),
            }
        }
    }

    fn read_string(&mut self) -> Result<(String, usize, usize), String> {
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.source.len() {
            let byte = self.source.as_bytes()[self.pos];
            if byte == b'\\' {
                self.pos += 1;
                if self.pos < self.source.len() {
                    let c = self.source[self.pos..].chars().next().unwrap();
                    self.pos += c.len_utf8();
                }
            } else if byte == b'"' {
                self.pos += 1;
                return match decode_json_string(&self.source[start..self.pos]) {
                    Some(value) => Ok((value, start, self.pos)),
                    None => self.fail(
                        "Invalid string (check the escapes, and replace raw line breaks and tabs)",
                        start,
                    ),
                };
            } else {
                let c = self.source[self.pos..].chars().next().unwrap();
                self.pos += c.len_utf8();
            }
        }
        self.fail("Unterminated string", start)
    }

    fn read_literal(&mut self) -> Result<(), String> {
        static LITERAL: OnceLock<Regex> = OnceLock::new();
        let re = LITERAL.get_or_init(|| {
            Regex::new(r"^(?:-?(?-u:\d)+(?:\.(?-u:\d)+)?(?:[eE][+-]?(?-u:\d)+)?|true|false|null)")
                .unwrap()
        });
        let window: String = self.source[self.pos..].chars().take(40).collect();
        let Some(found) = re.find(&window) else {
            return self.fail("Unexpected token", self.pos);
        };
        self.pos += found.end();
        Ok(())
    }

    fn read_value(&mut self, path: &[Part], strings: &mut Vec<JsonString>) -> Result<(), String> {
        self.skip_space()?;
        if path.len() > MAX_DEPTH {
            return self.fail(
                &format!("Nested more than {MAX_DEPTH} levels deep"),
                self.pos,
            );
        }
        match self.peek() {
            Some(b'"') => {
                let (value, start, end) = self.read_string()?;
                strings.push(JsonString {
                    path: path.to_vec(),
                    name: None,
                    meta: false,
                    value,
                    line: 0,
                    start,
                    end,
                });
                Ok(())
            }
            Some(b'{') => self.read_object(path, strings),
            Some(b'[') => self.read_array(path, strings),
            _ => self.read_literal(),
        }
    }

    fn read_object(&mut self, path: &[Part], strings: &mut Vec<JsonString>) -> Result<(), String> {
        self.pos += 1;
        self.skip_space()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_space()?;
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(());
            }
            if self.peek() != Some(b'"') {
                return self.fail("Expected a string key", self.pos);
            }
            let (key, _, _) = self.read_string()?;
            self.skip_space()?;
            if self.peek() != Some(b':') {
                return self.fail("Expected \":\"", self.pos);
            }
            self.pos += 1;
            let mut child = path.to_vec();
            child.push(Part::Key(key));
            self.read_value(&child, strings)?;
            self.skip_space()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return self.fail("Expected \",\" or \"}\"", self.pos),
            }
        }
    }

    fn read_array(&mut self, path: &[Part], strings: &mut Vec<JsonString>) -> Result<(), String> {
        self.pos += 1;
        let mut index = 0usize;
        loop {
            self.skip_space()?;
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(());
            }
            let mut child = path.to_vec();
            child.push(Part::Index(index));
            index += 1;
            self.read_value(&child, strings)?;
            self.skip_space()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return self.fail("Expected \",\" or \"]\"", self.pos),
            }
        }
    }
}

pub(crate) fn parse_json_strings(source: &str) -> Result<Vec<JsonString>, String> {
    let mut parser = Parser { source, pos: 0 };
    let mut strings = Vec::new();
    parser.read_value(&[], &mut strings)?;
    parser.skip_space()?;
    if parser.pos < source.len() {
        return parser.fail("Unexpected trailing content", parser.pos);
    }
    let mut line = 1usize;
    let mut cursor = 0usize;
    for entry in strings.iter_mut() {
        while cursor < entry.start {
            if source.as_bytes()[cursor] == b'\n' {
                line += 1;
            }
            cursor += 1;
        }
        entry.line = line;
    }
    mark_metadata(&mut strings);
    Ok(strings)
}

pub(crate) fn path_key(path: &[Part]) -> String {
    path.iter()
        .map(|part| match part {
            Part::Key(key) => key.clone(),
            Part::Index(index) => format!("[{index}]"),
        })
        .collect::<Vec<_>>()
        .join(".")
        .replace(".[", "[")
}

pub(crate) fn entry_key(entry: &JsonString) -> String {
    entry.name.clone().unwrap_or_else(|| path_key(&entry.path))
}

fn non_prose(value: &str) -> bool {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            r"(?i)^https?://",
            r"^[#@][A-Za-z0-9_-]+$",
            r"(?i)^[A-Za-z0-9_-]+\.(?:png|jpe?g|gif|webp|svg|ogg|wav|mp3|mp4|ttf|otf|json|ya?ml|txt|prefab|asset|tscn|glb|fbx)$",
            r"^[a-z0-9]+(?:[._/-][a-z0-9]+)+$",
            r"^[a-z0-9_]+$",
            r"^[A-Z0-9_]{3,}$",
        ]
        .iter()
        .map(|source| Regex::new(source).unwrap())
        .collect()
    });
    patterns.iter().any(|pattern| pattern.is_match(value))
}

/// Whether a string value is text a person reads, as `strings` decides it.
pub(crate) fn looks_translatable(value: &str) -> bool {
    static CAPITAL: OnceLock<Regex> = OnceLock::new();
    static ENDING: OnceLock<Regex> = OnceLock::new();
    let text = value.trim();
    if text.chars().count() < 2 {
        return false;
    }
    if non_prose(text) {
        return false;
    }
    if text.chars().any(char::is_whitespace) {
        return true;
    }
    let capital = CAPITAL.get_or_init(|| Regex::new(r"^\p{Lu}\p{Ll}+$").unwrap());
    if capital.is_match(text) {
        return true;
    }
    let ending = ENDING.get_or_init(|| Regex::new(r"[.!?…]$").unwrap());
    ending.is_match(text) && text.chars().count() > 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_keys_paths_and_lines() {
        let strings = parse_json_strings("{\n  \"a\": {\n    \"b\": \"Hi there\"\n  }\n}").unwrap();
        assert_eq!(strings.len(), 1);
        assert_eq!(entry_key(&strings[0]), "a.b");
        assert_eq!(strings[0].line, 3);
        assert!(looks_translatable(&strings[0].value));
    }

    #[test]
    fn an_empty_key_and_a_key_ending_in_a_bracket_keep_their_dot() {
        let strings = parse_json_strings("{\"\": {\"b\": \"Hello there\"}}").unwrap();
        assert_eq!(entry_key(&strings[0]), ".b");
        let bracket = parse_json_strings("{\"a[\": {\"b\": \"Hello there\"}}").unwrap();
        assert_eq!(entry_key(&bracket[0]), "a[.b");
    }

    #[test]
    fn metadata_and_catalog_names() {
        let strings = parse_json_strings(
            "{\"strings\":{\"k\":{\"localizations\":{\"en\":{\"stringUnit\":{\"value\":\"A label\"}}}}},\"sourceLanguage\":\"en\"}",
        )
        .unwrap();
        assert_eq!(entry_key(&strings[0]), "k");
        let arb = parse_json_strings("{\"@@locale\":\"en\",\"x\":\"Hello there\"}").unwrap();
        assert!(arb[0].meta);
        assert!(catalog_note(&arb).is_none());
    }

    #[test]
    fn comments_and_escapes_are_read() {
        let strings = parse_json_strings("// note\n{\"x\": \"a\\u00e9b\"}").unwrap();
        assert_eq!(strings[0].value, "aéb");
    }

    #[test]
    fn broken_json_reports_a_line() {
        let error = parse_json_strings("{\"x\": \"a\"} junk").unwrap_err();
        assert!(error.contains("line 1"), "{error}");
    }

    #[test]
    fn the_error_column_counts_utf16_units() {
        let error = parse_json_strings("\"😀\" junk").unwrap_err();
        assert!(error.contains("column 6"), "{error}");
    }

    #[test]
    fn a_lone_surrogate_escape_becomes_a_replacement_character() {
        let strings = parse_json_strings("{\"x\": \"\\ud800\"}").unwrap();
        assert_eq!(strings[0].value, "\u{fffd}");
        let orphan_low = parse_json_strings("{\"x\": \"\\udc00\"}").unwrap();
        assert_eq!(orphan_low[0].value, "\u{fffd}");
    }

    #[test]
    fn a_surrogate_pair_becomes_one_character() {
        let strings = parse_json_strings("{\"x\": \"\\ud83d\\ude00\"}").unwrap();
        assert_eq!(strings[0].value, "😀");
    }
}
