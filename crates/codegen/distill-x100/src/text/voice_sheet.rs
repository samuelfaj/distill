// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text voice`: the measurable half of a voice sheet
//! (upstream `lib/voice-sheet.mjs`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde::Serialize;

use super::claims::prose_sentences;
use super::model::Num;
use super::report::counted;
use super::text::{js_number, round};
use super::voice::{Voice, add_voice, voice_of};
use super::{check_stdin_twice, parse_command, read_source_in};
use crate::{CmdResult, Ctx, Fail};

const VOICE_HELP: &str = r#"100x text voice: Measure how a text sounds: rhythm, contractions, person, questions. Two files compare.

Usage
  100x text voice <file> [<after>]

Options
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text voice old.md new.md

Reports and exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const MIN_TERM_USES: usize = 3;
const MAX_TERMS: usize = 10;
const DATE_WORDS: &[&str] = &[
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

#[derive(Serialize)]
struct Length {
    mean: Num,
    median: usize,
    p90: usize,
    max: usize,
}

#[derive(Serialize)]
struct Term {
    term: String,
    uses: usize,
}

#[derive(Serialize)]
pub(crate) struct Sheet {
    sentences: usize,
    words: usize,
    length: Option<Length>,
    contractions: usize,
    #[serde(rename = "firstPersonSentences")]
    first_person_sentences: usize,
    #[serde(rename = "youSentences")]
    you_sentences: usize,
    questions: usize,
    register: String,
    terms: Vec<Term>,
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

fn percentile(sorted: &[usize], share: f64) -> usize {
    let at = ((sorted.len() as f64 * share) as usize).min(sorted.len() - 1);
    sorted[at]
}

fn register_of(voice: &Voice, sentences: usize) -> &'static str {
    if sentences == 0 {
        return "unknown";
    }
    let rate = voice.contractions as f64 / sentences as f64;
    if rate >= 0.15 {
        "friendly: contractions are common"
    } else if rate >= 0.03 {
        "neutral: a few contractions"
    } else {
        "formal: almost no contractions"
    }
}

pub(crate) fn voice_sheet(source: &str, file: Option<&str>) -> Sheet {
    let sentences = prose_sentences(source, file);
    let mut lengths: Vec<usize> = sentences
        .iter()
        .map(|sentence| {
            regex(&WORD, r"[\p{L}\p{N}]+(?:['’-][\p{L}\p{N}]+)*")
                .find_iter(&sentence.text)
                .count()
        })
        .collect();
    lengths.sort_unstable();
    let mut voice = Voice::default();
    for sentence in &sentences {
        add_voice(&mut voice, &sentence.text);
    }
    let you = insensitive(&YOU, r"(?-u:\b)you(?:r|rs|rself)?(?-u:\b)");
    let with_first_person = sentences
        .iter()
        .filter(|sentence| voice_of(&sentence.text).first_person > 0)
        .count();
    let with_you = sentences
        .iter()
        .filter(|sentence| you.is_match(&sentence.text))
        .count();
    let code_mark = regex(&CODE_MARK, r"(?-u:\b)CODE(?-u:\b)");
    let prose: Vec<String> = sentences
        .iter()
        .map(|sentence| code_mark.replace_all(&sentence.text, " ").into_owned())
        .collect();
    let term_start = regex(&TERM_START, r"\p{Lu}[\p{L}\p{N}]+");
    let mut candidates: HashSet<String> = HashSet::new();
    for text in &prose {
        for found in term_start.find_iter(text) {
            if mid_sentence_name(text, found.start()) {
                candidates.insert(found.as_str().to_owned());
            }
        }
    }
    let mut uses: HashMap<String, usize> = HashMap::new();
    let word = regex(&WORD, r"[\p{L}\p{N}]+(?:['’-][\p{L}\p{N}]+)*");
    for text in &prose {
        for found in word.find_iter(text) {
            if candidates.contains(found.as_str()) {
                *uses.entry(found.as_str().to_owned()).or_insert(0) += 1;
            }
        }
    }
    let mut terms: Vec<(String, usize)> = uses
        .into_iter()
        .filter(|(term, n)| *n >= MIN_TERM_USES && !DATE_WORDS.contains(&term.as_str()))
        .collect();
    terms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    terms.truncate(MAX_TERMS);
    let words: usize = lengths.iter().sum();
    let length = if sentences.is_empty() {
        None
    } else {
        Some(Length {
            mean: Num(round(words as f64 / sentences.len() as f64, 1)),
            median: percentile(&lengths, 0.5),
            p90: percentile(&lengths, 0.9),
            max: *lengths.last().unwrap(),
        })
    };
    Sheet {
        sentences: sentences.len(),
        words,
        length,
        contractions: voice.contractions,
        first_person_sentences: with_first_person,
        you_sentences: with_you,
        questions: voice.questions,
        register: register_of(&voice, sentences.len()).to_owned(),
        terms: terms
            .into_iter()
            .map(|(term, uses)| Term { term, uses })
            .collect(),
    }
}

/// The JS lookbehind `(?<=[\p{Ll}\p{N},;:)] )` reads the two characters before a capitalized word.
fn mid_sentence_name(text: &str, start: usize) -> bool {
    let mut before = text[..start].chars().rev();
    before.next() == Some(' ')
        && before.next().is_some_and(|c| {
            c.is_lowercase() || c.is_numeric() || matches!(c, ',' | ';' | ':' | ')')
        })
}

static WORD: OnceLock<Regex> = OnceLock::new();
static YOU: OnceLock<Regex> = OnceLock::new();
static CODE_MARK: OnceLock<Regex> = OnceLock::new();
static TERM_START: OnceLock<Regex> = OnceLock::new();

const ARROW: &str = "→";

fn person(sheet: &Sheet) -> String {
    let mut parts = Vec::new();
    if sheet.you_sentences > 0 {
        parts.push(format!(
            "\"you\" in {}",
            counted(sheet.you_sentences, "sentence")
        ));
    }
    if sheet.first_person_sentences > 0 {
        parts.push(format!(
            "\"I\" or \"we\" in {}",
            counted(sheet.first_person_sentences, "sentence")
        ));
    }
    if parts.is_empty() {
        "neither \"you\" nor \"I\" or \"we\"".to_owned()
    } else {
        parts.join("; ")
    }
}

fn terms(sheet: &Sheet) -> String {
    if sheet.terms.is_empty() {
        format!("none used {MIN_TERM_USES} or more times")
    } else {
        sheet
            .terms
            .iter()
            .map(|term| format!("{} ({})", term.term, term.uses))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn pad_end(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - length))
}

pub(crate) fn format_voice_sheet(
    sheet: &Sheet,
    file: Option<&str>,
    after: Option<&Sheet>,
    after_file: Option<&str>,
) -> String {
    let title = format!(
        "Voice measures{}",
        match file {
            Some(file) => format!(
                ": {file}{}",
                after_file.map_or(String::new(), |after| format!(" {ARROW} {after}"))
            ),
            None => String::new(),
        }
    );
    if sheet.sentences == 0 || after.is_some_and(|after| after.sentences == 0) {
        let empty = if sheet.sentences == 0 {
            file
        } else {
            after_file
        };
        return format!(
            "{title}\n\nNo prose sentences found{}.",
            empty.map_or(String::new(), |empty| format!(" in {empty}"))
        );
    }
    let both = |measure: &dyn Fn(&Sheet) -> String| match after {
        Some(after) => format!("{} {ARROW} {}", measure(sheet), measure(after)),
        None => measure(sheet),
    };
    let rhythm = match after {
        Some(after) => format!(
            "mean {} {ARROW} {}, median {} {ARROW} {}, 90% under {} {ARROW} {}, longest {} {ARROW} {}",
            js_number(sheet.length.as_ref().unwrap().mean.0),
            js_number(after.length.as_ref().unwrap().mean.0),
            sheet.length.as_ref().unwrap().median,
            after.length.as_ref().unwrap().median,
            sheet.length.as_ref().unwrap().p90 + 1,
            after.length.as_ref().unwrap().p90 + 1,
            sheet.length.as_ref().unwrap().max,
            after.length.as_ref().unwrap().max
        ),
        None => format!(
            "mean {} words, median {}, 90% under {}, longest {}",
            js_number(sheet.length.as_ref().unwrap().mean.0),
            sheet.length.as_ref().unwrap().median,
            sheet.length.as_ref().unwrap().p90 + 1,
            sheet.length.as_ref().unwrap().max
        ),
    };
    let rows = [
        (
            "Size",
            both(&|x| format!("{}, {} words", counted(x.sentences, "sentence"), x.words)),
        ),
        ("Rhythm", rhythm),
        ("Register", both(&|x| x.register.clone())),
        ("Contractions", both(&|x| js_number(x.contractions as f64))),
        ("Person", both(&|x| person(x))),
        ("Questions", both(&|x| js_number(x.questions as f64))),
        (
            "Terms",
            match after {
                Some(after) => format!("{} {ARROW} {}", terms(sheet), terms(after)),
                None => terms(sheet),
            },
        ),
    ];
    let mut lines = vec![title, String::new()];
    for (label, value) in rows {
        lines.push(format!("{}{value}", pad_end(&format!("{label}:"), 15)));
    }
    lines.push(String::new());
    lines.push("These numbers fill the measured lines of a voice sheet (references/long-text.md). A person writes the rest: Reader (who the text is for), Keep (what must survive) and Do not touch (code, quotes, names).".to_owned());
    lines.join("\n")
}

/// What a text sounds like is in its words, not in the braces and keys around
/// them: a strings file is read as its string values, each one a sentence
/// (upstream `voiceText`).
fn voice_text(ctx: &Ctx<'_>, path: &str) -> Result<String, Fail> {
    let source = read_source_in(&ctx.cwd, path)?;
    let format = super::strings_cmd::strings_format(path, None, &source);
    if format == "lines" || format == "prose" {
        return Ok(source);
    }
    let listed = super::strings_cmd::list_strings(&source, &format, false, None)
        .map_err(|message| Fail::code(2, format!("{path}: {message}")))?;
    let ends_sentence = |text: &str| {
        let trimmed = text.trim_end_matches(['"', '\'', ')', ']']);
        trimmed.ends_with(['.', '!', '?', '…'])
    };
    Ok(listed
        .editable
        .iter()
        .map(|entry| entry.value.trim())
        .filter(|text| !text.is_empty())
        .map(|text| {
            if ends_sentence(text) {
                text.to_owned()
            } else {
                format!("{text}.")
            }
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

pub(crate) fn run_voice(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(VOICE_HELP);
        return Ok(0);
    }
    let parsed = parse_command("voice", argv, &[("json", false)])?;
    if parsed.positionals.is_empty() || parsed.positionals.len() > 2 {
        return Err(Fail::code(
            2,
            "voice needs one file, or two files (<before> <after>) to compare how they sound",
        ));
    }
    check_stdin_twice("voice", &parsed.positionals)?;
    let before_path = &parsed.positionals[0];
    let before = voice_text(ctx, before_path)?;
    let sheet = voice_sheet(&before, Some(before_path));
    let after_sheet = match parsed.positionals.get(1) {
        Some(after_path) => {
            let after = voice_text(ctx, after_path)?;
            Some(voice_sheet(&after, Some(after_path)))
        }
        None => None,
    };
    if parsed.flag("json") {
        let value = match &after_sheet {
            Some(after) => serde_json::json!({ "before": sheet, "after": after }),
            None => serde_json::to_value(&sheet).map_err(|error| Fail::new(error.to_string()))?,
        };
        let value =
            serde_json::to_string_pretty(&value).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(super::in_our_words(&value));
    } else {
        ctx.say(super::in_our_words(&format_voice_sheet(
            &sheet,
            Some(before_path),
            after_sheet.as_ref(),
            parsed.positionals.get(1).map(String::as_str),
        )));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_sheet_counts_the_demo_text() {
        let sheet = voice_sheet(include_str!("fixtures/padded.demo"), Some("padded.demo"));
        assert_eq!(sheet.sentences, 6);
        assert_eq!(sheet.words, 85);
        let length = sheet.length.as_ref().expect("length");
        assert_eq!(length.mean.0, 14.2);
        assert_eq!((length.median, length.p90, length.max), (11, 27, 27));
        assert_eq!(sheet.contractions, 1);
        assert_eq!(sheet.first_person_sentences, 2);
        assert_eq!(sheet.you_sentences, 1);
        assert_eq!(sheet.questions, 0);
        assert_eq!(sheet.register, "friendly: contractions are common");
    }

    #[test]
    fn an_empty_text_has_no_length() {
        let sheet = voice_sheet("", Some("empty.md"));
        assert_eq!(sheet.sentences, 0);
        assert!(sheet.length.is_none());
        assert_eq!(sheet.register, "unknown");
        let text = format_voice_sheet(&sheet, Some("empty.md"), None, None);
        assert!(text.ends_with("No prose sentences found in empty.md."));
    }
}
