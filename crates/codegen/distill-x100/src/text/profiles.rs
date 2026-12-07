// Modified for Distill by Samuel Fajreldines, 2026.
//! Profiles, levels and input guessing (upstream `lib/profiles.mjs`).

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

pub const LEVEL_NAMES: &[&str] = &["light", "standard", "strict"];

pub struct ProfileConfig {
    #[allow(dead_code)]
    pub label: &'static str,
    pub instruction: [usize; 2],
    pub description: [usize; 2],
    pub paragraph_sentences: usize,
    pub weights: HashMap<&'static str, f64>,
}

fn make_profile(
    label: &'static str,
    instruction: [usize; 2],
    description: [usize; 2],
    paragraph_sentences: usize,
    weights: &[(&'static str, f64)],
) -> ProfileConfig {
    ProfileConfig {
        label,
        instruction,
        description,
        paragraph_sentences,
        weights: weights.iter().copied().collect(),
    }
}

pub fn profile(name: &str) -> Option<ProfileConfig> {
    Some(match name {
        "ui" => make_profile(
            "UI strings: buttons, labels, tooltips, errors, dialogs",
            [12, 18],
            [14, 22],
            3,
            &[("emoji-decoration", 0.5), ("sales-language", 0.5)],
        ),
        "docs" => make_profile(
            "Documentation: README, guides, API docs, release notes, help articles",
            [22, 28],
            [27, 34],
            6,
            &[
                ("bold-decoration", 0.5),
                ("meta-text", 0.5),
                ("ending-summary", 0.5),
                ("uniform-rhythm", 0.5),
                ("contrast-closer", 0.5),
            ],
        ),
        "article" => make_profile(
            "Long-form prose: articles, essays, blog posts, reports, newsletters",
            [30, 40],
            [32, 42],
            7,
            &[
                ("heading-case", 0.5),
                ("nominalization", 0.5),
                ("passive-voice", 0.5),
                ("plain-word", 0.5),
                ("idiom", 0.5),
                ("wordy-phrase", 0.5),
            ],
        ),
        "message" => make_profile(
            "Messages: email, chat, comments, PR text, commit messages, replies",
            [24, 32],
            [28, 36],
            6,
            &[("exclamation-density", 0.5)],
        ),
        "marketing" => make_profile(
            "Marketing and product copy: landing pages, store pages, app descriptions",
            [20, 28],
            [24, 32],
            5,
            &[
                ("triad", 0.5),
                ("sales-language", 0.5),
                ("passive-voice", 0.5),
                ("plain-word", 0.5),
                ("idiom", 0.5),
                ("wordy-phrase", 0.5),
            ],
        ),
        "narrative" => make_profile(
            "Fiction, dialogue, flavor text, lore, speeches",
            [60, 90],
            [60, 90],
            99,
            &[
                ("negative-parallelism", 0.5),
                ("stock-vocabulary", 0.5),
                ("profound-saying", 0.5),
                ("one-line-closer", 0.0),
                ("dashes", 0.0),
            ],
        ),
        _ => return None,
    })
}

pub struct SentenceLimits {
    pub instruction: (usize, usize),
    pub description: (usize, usize),
}

pub fn sentence_limits(profile_name: &str, level: &str, kind: &str) -> (usize, usize) {
    let config = profile(profile_name).expect("known profile");
    let [warn, hard] = if kind == "instruction" {
        config.instruction
    } else {
        config.description
    };
    let ste = match level {
        "light" => Some((1.3, false)),
        "strict" => Some((1.0, true)),
        _ => Some((1.0, false)),
    };
    let (scale, strict_limits) = ste.unwrap();
    if strict_limits && profile_name != "narrative" {
        let cap = if kind == "instruction" { 20 } else { 25 };
        return (warn.min(cap), hard.min(cap + 4));
    }
    (
        (warn as f64 * scale).round() as usize,
        (hard as f64 * scale).round() as usize,
    )
}

pub const PROSE_EXTENSIONS: &[&str] = &[".md", ".mdx", ".markdown", ".rst", ".adoc"];

fn extension(file: &str) -> Option<String> {
    let dot = file.rfind('.')?;
    Some(file[dot..].to_lowercase())
}

/// The structured format a file's extension names, or none.
pub fn structured_format(file: Option<&str>, source: &str) -> Option<&'static str> {
    let file = file?;
    let extension = extension(file)?;
    if extension == ".xml" {
        return if source.trim_start().starts_with('<') && xml_root(source) == "resources" {
            Some("xml")
        } else {
            None
        };
    }
    Some(match extension.as_str() {
        ".json" | ".jsonc" | ".arb" | ".xcstrings" => "json",
        ".properties" | ".strings" => "kv",
        ".csv" | ".tsv" => "csv",
        _ => return None,
    })
}

fn xml_root(source: &str) -> &str {
    static ROOT: OnceLock<Regex> = OnceLock::new();
    let re = ROOT.get_or_init(|| Regex::new(r"<([A-Za-z_][A-Za-z0-9_.:-]*)").unwrap());
    re.captures(source)
        .and_then(|caps| caps.get(1))
        .map_or("", |m| m.as_str())
}

pub const PROSE_LINE_WORDS: usize = 15;

fn column_row(line: &str) -> bool {
    static ROW: OnceLock<Regex> = OnceLock::new();
    let re = ROW.get_or_init(|| Regex::new(r"^\s*\S+(?: \S+){0,3}").unwrap());
    let Some(m) = re.find(line) else {
        return false;
    };
    let before = line[..m.end()].chars().last();
    if matches!(before, Some('.') | Some('!') | Some('?')) {
        return false;
    }
    let rest = &line[m.end()..];
    let after = if let Some(rest) = rest.strip_prefix("  ") {
        rest.trim_start_matches(' ').chars().next()
    } else if let Some(rest) = rest.strip_prefix('\t') {
        rest.chars().next()
    } else {
        None
    };
    after.is_some_and(|c| !c.is_whitespace())
}

fn words_of(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

pub fn infer_profile(file: Option<&str>, text: &str, format: Option<&str>) -> &'static str {
    let guess = guess_profile(file, text);
    if guess == "ui" && format == Some("prose") {
        return "docs";
    }
    guess
}

fn guess_profile(file: Option<&str>, text: &str) -> &'static str {
    static MESSAGE_HEAD: OnceLock<Regex> = OnceLock::new();
    static CODE_OPEN: OnceLock<Regex> = OnceLock::new();
    static INLINE_CODE: OnceLock<Regex> = OnceLock::new();
    static TABLE_ROW: OnceLock<Regex> = OnceLock::new();
    static TABLE_DELIM: OnceLock<Regex> = OnceLock::new();
    static LIST_LINE: OnceLock<Regex> = OnceLock::new();
    static ANY_HEADING: OnceLock<Regex> = OnceLock::new();
    static HEADINGS: OnceLock<Regex> = OnceLock::new();
    static GREETING: OnceLock<Regex> = OnceLock::new();

    if structured_format(file, text).is_some() {
        return "ui";
    }
    let head =
        MESSAGE_HEAD.get_or_init(|| Regex::new(r"(?i)^\s*(?:subject|from|to|cc|date):\s").unwrap());
    if head.is_match(text) {
        return "message";
    }
    let words = words_of(text).len();
    let lines: Vec<&str> = text
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .collect();
    let longest = lines
        .iter()
        .map(|line| words_of(line).len())
        .max()
        .unwrap_or(0);
    let code_open = CODE_OPEN.get_or_init(|| Regex::new(r"(?m)^\s{0,3}(?:```|~~~)").unwrap());
    let inline_code = INLINE_CODE.get_or_init(|| Regex::new(r"`[^`\n]+`").unwrap());
    let has_code = code_open.is_match(text) || inline_code.find_iter(text).count() >= 3;
    let table_row = TABLE_ROW.get_or_init(|| Regex::new(r"(?m)^[ \t]*\|.+\|[ \t]*$").unwrap());
    let table_delim =
        TABLE_DELIM.get_or_init(|| Regex::new(r"(?m)^[ \t]*\|?[ \t]*:?-{2,}").unwrap());
    let has_table = table_row.is_match(text) && table_delim.is_match(text);
    let list_re = LIST_LINE.get_or_init(|| Regex::new(r"^\s*(?:[-*+]|(?-u:\d)+[.)])\s").unwrap());
    let list_lines = lines.iter().filter(|line| list_re.is_match(line)).count();
    if has_code || has_table || (lines.len() >= 4 && list_lines as f64 / lines.len() as f64 > 0.25)
    {
        return "docs";
    }
    let column_rows = lines.iter().filter(|line| column_row(line)).count();
    let any_heading = ANY_HEADING.get_or_init(|| Regex::new(r"(?m)^\s{0,3}#{1,6}\s").unwrap());
    if column_rows >= 4
        && column_rows as f64 / lines.len() as f64 >= 0.25
        && longest < 40
        && !any_heading.is_match(text)
    {
        return "ui";
    }
    if any_heading.is_match(text) {
        let headings_re = HEADINGS.get_or_init(|| Regex::new(r"^\s{0,3}#{2,6}\s").unwrap());
        let headings: Vec<&&str> = lines
            .iter()
            .filter(|line| headings_re.is_match(line))
            .collect();
        let questions = headings
            .iter()
            .filter(|line| line.trim_end().ends_with('?'))
            .count();
        if headings.len() >= 3 && questions as f64 / headings.len() as f64 >= 0.5 {
            return "docs";
        }
        let prose_lines = lines
            .iter()
            .filter(|line| !any_heading.is_match(line) && !list_re.is_match(line))
            .count();
        let average = if prose_lines > 0 {
            words as f64 / prose_lines as f64
        } else {
            0.0
        };
        return if words >= 200 && average >= 30.0 {
            "article"
        } else {
            "docs"
        };
    }
    if lines.len() >= 3 && words as f64 / (lines.len() as f64) < 7.0 && longest < PROSE_LINE_WORDS {
        return "ui";
    }
    let greeting = GREETING.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:hi|hello|hey|dear|thanks|thank you)(?-u:\b)").unwrap()
    });
    if greeting.is_match(text) && words < 400 {
        return "message";
    }
    if words < 40 {
        return if longest >= PROSE_LINE_WORDS {
            "docs"
        } else {
            "ui"
        };
    }
    "article"
}
