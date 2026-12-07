// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text plan`: split a long text into chunks, worst first
//! (upstream `lib/plan.mjs`).

use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use super::lint::{LintOptions, lint_source};
use super::model::Num;
use super::profiles::LEVEL_NAMES;
use super::report::counted;
use super::text::{count_words, js_number};
use super::{check_stdin_twice, number_option, parse_command, pick, read_source_in};
use crate::{CmdResult, Ctx, Fail};

const PLAN_HELP: &str = r#"100x text plan: Split a long text into chunks, worst first.

Usage
  100x text plan <file>

Options
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --json              machine-readable output
  --chunk <words>     words per chunk (default 1200)
  --min <words>       the shortest chunk worth making (default 250)
  -h, --help          show this help

Example
  100x text plan handbook.md --chunk 800

Reports and exits 0. A usage error exits 2.
Run "100x text --help" for every command."#;

const TOO_SHORT_TO_SPLIT: usize = 50;

#[derive(Clone, Copy)]
struct Fence {
    character: char,
    length: usize,
    quoted: bool,
}

fn regex(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).unwrap())
}

fn indent_width(text: &str) -> usize {
    text.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn unquote(line: &str) -> (bool, &str) {
    static QUOTE: OnceLock<Regex> = OnceLock::new();
    let quote = regex(&QUOTE, r"^ {0,3}(?:>[ \t]?)+");
    match quote.find(line) {
        Some(found) => (true, &line[found.end()..]),
        None => (false, line),
    }
}

fn fence_opener(line: &str) -> Option<Fence> {
    static START: OnceLock<Regex> = OnceLock::new();
    let start = regex(&START, r"^([ \t]*)(`{3,}|~{3,})");
    let (quoted, rest) = unquote(line);
    let caps = start.captures(rest)?;
    let run = caps.get(2).unwrap();
    if run.as_str().starts_with('`') && rest[run.end()..].contains('`') {
        return None;
    }
    let indent = indent_width(caps.get(1).unwrap().as_str());
    if quoted && indent > 3 {
        return None;
    }
    let run = run.as_str();
    Some(Fence {
        character: run.chars().next().unwrap(),
        length: run.chars().count(),
        quoted,
    })
}

fn closes_fence(line: &str, fence: &Fence) -> bool {
    static END: OnceLock<Regex> = OnceLock::new();
    let end = regex(&END, r"^([ \t]*)(`{3,}|~{3,})[ \t]*$");
    let (_, rest) = if fence.quoted {
        unquote(line)
    } else {
        (false, line)
    };
    let Some(caps) = end.captures(rest) else {
        return false;
    };
    let run = caps.get(2).unwrap().as_str();
    let indent = indent_width(caps.get(1).unwrap().as_str());
    run.starts_with(fence.character) && run.chars().count() >= fence.length && indent <= 3
}

fn fence_lines(lines: &[String]) -> Vec<bool> {
    let mut fence: Option<Fence> = None;
    lines
        .iter()
        .map(|line| {
            if let Some(open) = fence {
                if closes_fence(line, &open) {
                    fence = None;
                }
                true
            } else {
                fence = fence_opener(line);
                fence.is_some()
            }
        })
        .collect()
}

struct Group {
    start: usize,
    end: usize,
    lines: Vec<String>,
}

fn paragraphs(lines: &[String]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut current: Option<Group> = None;
    let in_fence = fence_lines(lines);
    for (i, text) in lines.iter().enumerate() {
        let blank = !in_fence[i] && text.trim().is_empty();
        if blank {
            if let Some(group) = current.take() {
                groups.push(group);
            }
            continue;
        }
        let group = current.get_or_insert_with(|| Group {
            start: i,
            end: i,
            lines: Vec::new(),
        });
        group.end = i;
        group.lines.push(text.clone());
    }
    if let Some(group) = current {
        groups.push(group);
    }
    groups
}

struct Section {
    heading: String,
    start: usize,
    lines: Vec<String>,
}

fn split_sections(lines: &[String]) -> Vec<Section> {
    static HEADING: OnceLock<Regex> = OnceLock::new();
    let heading = regex(&HEADING, r"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$");
    let in_fence = fence_lines(lines);
    let mut sections = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut current = Section {
        heading: String::new(),
        start: 0,
        lines: Vec::new(),
    };
    for (i, text) in lines.iter().enumerate() {
        let found = if in_fence[i] {
            None
        } else {
            heading.captures(text)
        };
        if let Some(caps) = found {
            if !current.lines.is_empty() {
                sections.push(current);
            }
            let level = caps.get(1).unwrap().as_str().chars().count();
            path.truncate(level - 1);
            path.resize(level, String::new());
            path[level - 1] = caps.get(2).unwrap().as_str().to_owned();
            current = Section {
                heading: path
                    .iter()
                    .filter(|part| !part.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" > "),
                start: i,
                lines: vec![text.clone()],
            };
        } else {
            current.lines.push(text.clone());
        }
    }
    if !current.lines.is_empty() {
        sections.push(current);
    }
    sections
}

struct Piece {
    start: usize,
    end: usize,
    words: usize,
    headings: Vec<String>,
}

struct ChunkText {
    id: usize,
    start_line: usize,
    end_line: usize,
    words: usize,
    heading: String,
    text: String,
}

fn plan_chunks(source: &str, chunk_words: f64, min_words: f64) -> Vec<ChunkText> {
    let lines: Vec<String> = source
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(str::to_owned)
        .collect();
    let mut chunks: Vec<Piece> = Vec::new();
    let mut open: Option<Piece> = None;
    let close = |open: &mut Option<Piece>, chunks: &mut Vec<Piece>| {
        if let Some(piece) = open.take() {
            chunks.push(piece);
        }
    };
    for section in split_sections(&lines) {
        let section_words = count_words(&section.lines.join("\n"));
        if open
            .as_ref()
            .is_some_and(|piece| piece.words as f64 >= min_words)
        {
            close(&mut open, &mut chunks);
        }
        if let Some(piece) = &mut open
            && (piece.words + section_words) as f64 <= chunk_words
        {
            piece.end = section.start + section.lines.len() - 1;
            piece.words += section_words;
            piece.headings.push(section.heading.clone());
            continue;
        }
        close(&mut open, &mut chunks);
        if section_words as f64 <= chunk_words {
            open = Some(Piece {
                start: section.start,
                end: section.start + section.lines.len() - 1,
                words: section_words,
                headings: vec![section.heading.clone()],
            });
            continue;
        }
        let mut piece: Option<Piece> = None;
        for group in paragraphs(&section.lines) {
            let group_words = count_words(&group.lines.join("\n"));
            let absolute_start = section.start + group.start;
            let absolute_end = section.start + group.end;
            if piece
                .as_ref()
                .is_some_and(|piece| (piece.words + group_words) as f64 > chunk_words)
            {
                chunks.push(piece.take().unwrap());
            }
            let current = piece.get_or_insert_with(|| Piece {
                start: absolute_start,
                end: absolute_end,
                words: 0,
                headings: vec![section.heading.clone()],
            });
            current.end = absolute_end;
            current.words += group_words;
        }
        if piece.is_some() {
            open = piece;
        }
    }
    close(&mut open, &mut chunks);
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| ChunkText {
            id: i + 1,
            start_line: chunk.start + 1,
            end_line: chunk.end + 1,
            words: chunk.words,
            heading: chunk
                .headings
                .iter()
                .find(|heading| !heading.is_empty())
                .cloned()
                .unwrap_or_else(|| "(start)".to_owned()),
            text: lines[chunk.start..=chunk.end].join("\n"),
        })
        .collect()
}

#[derive(Serialize)]
struct Chunk {
    id: usize,
    #[serde(rename = "startLine")]
    start_line: usize,
    #[serde(rename = "endLine")]
    end_line: usize,
    words: usize,
    heading: String,
    slop: Num,
    #[serde(rename = "slopBand")]
    slop_band: String,
    clarity: Num,
    #[serde(rename = "clarityBand")]
    clarity_band: String,
}

#[derive(Serialize)]
struct Plan {
    profile: String,
    #[serde(rename = "profileInferred")]
    profile_inferred: bool,
    level: String,
    words: Num,
    sentences: Num,
    slop: Num,
    #[serde(rename = "slopBand")]
    slop_band: String,
    clarity: Num,
    #[serde(rename = "clarityBand")]
    clarity_band: String,
    chunks: Vec<Chunk>,
}

struct Options {
    pub profile: Option<String>,
    pub level: String,
    pub file: Option<String>,
    pub chunk_words: f64,
    pub min_words: f64,
}

fn plan_document(source: &str, options: &Options) -> Result<Plan, Fail> {
    let whole = lint_source(
        source,
        &LintOptions {
            profile: options.profile.clone(),
            level: Some(options.level.clone()),
            format: Some("prose".to_owned()),
            file: options.file.clone(),
            ..Default::default()
        },
    )
    .map_err(Fail::new)?;
    let chunks = plan_chunks(source, options.chunk_words, options.min_words)
        .into_iter()
        .map(|chunk| -> Result<Chunk, Fail> {
            let report = lint_source(
                &chunk.text,
                &LintOptions {
                    profile: Some(whole.profile.clone()),
                    level: Some(whole.level.clone()),
                    format: Some("prose".to_owned()),
                    file: None,
                    ..Default::default()
                },
            )
            .map_err(Fail::new)?;
            Ok(Chunk {
                id: chunk.id,
                start_line: chunk.start_line,
                end_line: chunk.end_line,
                words: chunk.words,
                heading: chunk.heading,
                slop: report.scores.slop,
                slop_band: report.scores.slop_band,
                clarity: report.scores.clarity,
                clarity_band: report.scores.clarity_band,
            })
        })
        .collect::<Result<Vec<_>, Fail>>()?;
    Ok(Plan {
        profile: whole.profile,
        profile_inferred: whole.profile_inferred,
        level: whole.level,
        words: whole.metrics.words,
        sentences: whole.metrics.sentences,
        slop: whole.scores.slop,
        slop_band: whole.scores.slop_band,
        clarity: whole.scores.clarity,
        clarity_band: whole.scores.clarity_band,
        chunks,
    })
}

fn pad_end(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if length >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - length))
}

fn table(rows: &[Vec<String>]) -> Vec<String> {
    let mut widths = vec![0usize; rows[0].len()];
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(index, cell)| pad_end(cell, widths[index]))
                .collect();
            cells.join("  ").trim_end().to_owned()
        })
        .collect()
}

fn format_plan(plan: &Plan, file: Option<&str>) -> String {
    let inferred = if plan.profile_inferred {
        " (inferred)"
    } else {
        ""
    };
    let head = format!(
        "{}  [{}{} · {}]  {}, {}",
        file.unwrap_or("(stdin)"),
        plan.profile,
        inferred,
        plan.level,
        counted(plan.words.0 as usize, "word"),
        counted(plan.sentences.0 as usize, "sentence")
    );
    if plan.words.0 == 0.0 {
        return format!("{head}\n  No text to split: the input has no words.");
    }
    if plan.words.0 < TOO_SHORT_TO_SPLIT as f64 {
        return format!(
            "{head}\n  Too short to split: under {TOO_SHORT_TO_SPLIT} words is one chunk. \"lint\" scores it whole."
        );
    }
    let mut rows: Vec<Vec<String>> = vec![vec![
        "chunk".to_owned(),
        "lines".to_owned(),
        "words".to_owned(),
        "slop".to_owned(),
        "clarity".to_owned(),
        "section".to_owned(),
    ]];
    for chunk in &plan.chunks {
        let section = chunk
            .heading
            .split(" > ")
            .last()
            .unwrap_or("")
            .chars()
            .take(60)
            .collect::<String>();
        rows.push(vec![
            js_number(chunk.id as f64),
            format!("{}-{}", chunk.start_line, chunk.end_line),
            js_number(chunk.words as f64),
            format!("{} {}", js_number(chunk.slop.0), chunk.slop_band),
            format!("{} {}", js_number(chunk.clarity.0), chunk.clarity_band),
            section,
        ]);
    }
    let mut lines = vec![
        head,
        format!(
            "  slop {}/1k {}   clarity {}/1k {}",
            js_number(plan.slop.0),
            plan.slop_band,
            js_number(plan.clarity.0),
            plan.clarity_band
        ),
        String::new(),
    ];
    lines.extend(table(&rows).into_iter().map(|row| format!("  {row}")));
    lines.join("\n")
}

pub(crate) fn run_plan(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(PLAN_HELP);
        return Ok(0);
    }
    let parsed = parse_command(
        "plan",
        argv,
        &[
            ("profile", true),
            ("level", true),
            ("json", false),
            ("chunk", true),
            ("min", true),
        ],
    )?;
    if parsed.positionals.len() != 1 {
        return Err(Fail::code(2, "plan needs one file"));
    }
    check_stdin_twice("plan", &parsed.positionals)?;
    let profile = pick(
        parsed.value("profile"),
        &[
            "auto",
            "ui",
            "docs",
            "article",
            "message",
            "marketing",
            "narrative",
        ],
        "auto",
        "profile",
    )?;
    let level = pick(parsed.value("level"), LEVEL_NAMES, "standard", "level")?;
    let chunk_words = number_option(parsed.value("chunk"), "chunk", Some(1200.0), 50.0)?.unwrap();
    let min_words = number_option(parsed.value("min"), "min", Some(250.0), 1.0)?.unwrap();
    let file = &parsed.positionals[0];
    let source = read_source_in(&ctx.cwd, file)?;
    let plan = plan_document(
        &source,
        &Options {
            profile: (profile != "auto").then_some(profile),
            level,
            file: (file != "-").then(|| file.clone()),
            chunk_words,
            min_words,
        },
    )?;
    if parsed.flag("json") {
        let text =
            serde_json::to_string_pretty(&plan).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(super::in_our_words(&text));
    } else {
        ctx.say(super::in_our_words(&format_plan(&plan, Some(file))));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_scores_one_chunk_for_the_demo_text() {
        let plan = plan_document(
            include_str!("fixtures/padded.demo"),
            &Options {
                profile: None,
                level: "standard".to_owned(),
                file: Some("padded.demo".to_owned()),
                chunk_words: 1200.0,
                min_words: 250.0,
            },
        )
        .expect("plan");
        assert_eq!(plan.profile, "docs");
        assert!(plan.profile_inferred);
        assert_eq!(plan.words.0, 87.0);
        assert_eq!(plan.chunks.len(), 1);
        let chunk = &plan.chunks[0];
        assert_eq!((chunk.start_line, chunk.end_line), (1, 4));
        assert_eq!(chunk.words, 87);
        assert_eq!(chunk.heading, "Rate limits");
    }

    #[test]
    fn blank_lines_inside_a_fence_do_not_split_a_paragraph() {
        let lines: Vec<String> = "```\nfirst\n\nsecond\n````\n"
            .lines()
            .map(str::to_owned)
            .collect();
        let fenced = fence_lines(&lines);
        assert_eq!(fenced, vec![true, true, true, true, true]);
        let groups = paragraphs(&lines);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].lines.len(), 5);
    }
}
