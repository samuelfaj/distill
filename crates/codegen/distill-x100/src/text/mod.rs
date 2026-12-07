// Modified for Distill by Samuel Fajreldines, 2026.
//! The writing checks of unslop-text, in Rust (`100x text`).

mod lint;
mod markdown;
mod model;
mod profiles;
mod report;
mod rules;
#[allow(clippy::module_inception)]
mod text;
mod vocab;

use std::path::Path;

use crate::{CmdResult, Ctx, Fail, args};

use lint::{LintOptions, lint_source};
use report::{counted, format_lint, format_summary_table};
use text::js_number;

pub const USAGE: &str = r#"100x text measures a text and checks that a rewrite kept its facts. Your agent writes the rewrite.

Usage: 100x text <command> [options]     "100x text <command> --help" lists that command's options

Measure
  100x text lint <file|dir|-> ...      Score padding, stock phrases and clarity. Read-only.
  100x text voice <file> [<after>]     Measure how a text sounds: rhythm, contractions, person.
  100x text plan <file>                Split a long text into chunks, worst first.
  100x text audit <file>               Find inconsistent capitalization, punctuation, wording.

Check a rewrite
  100x text check <before> <after>     Check that a rewrite kept the facts, then compare scores.
  100x text claims <file>              List a text's sentences, or what a rewrite cut or added.
  100x text claims <before> <after>
  100x text diff <before> <after>      Show every sentence a rewrite changed, side by side.

Snapshots
  100x text begin <file|dir> ...       Save the originals before you edit.
  100x text finish                     Check every saved file against its original.
  100x text restore <file|all>         Put saved originals back.

UI strings
  100x text strings <file>             Export the editable strings of a file as JSON.
  100x text apply <file> <edits.json>  Put edited strings back and check them. Dry run by default.

Reference
  100x text words                      Print plain-word swaps, wordy phrases and idioms.
  100x text rules                      List every rule with its weight.
  100x text profiles                   List the surface profiles.
  100x text demo                       A padded text, its rewrite, a pass and a failing copy.

Examples
  100x text lint README.md                      Score a file and list what to fix.
  100x text begin docs/ && 100x text finish        Save the originals, edit, then check each one.
  100x text check old.md new.md                 Check that the rewrite kept the facts.
  100x text claims old.md new.md                List only what the rewrite cut, replaced or added.
  100x text demo                                A padded text, its rewrite, a pass and a fail.
  100x text strings en.json --out edits.json    Export UI strings; put them back with apply.

Options (a command rejects an option it does not take)
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --format <name>     auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>     csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings       also use strings that look like code, paths or ids
  --json              machine-readable output
  --max <n>           how many findings to list
  --fail-above <n>    exit 1 when a slop score is above this
  --summary           several files: print only the table of scores
  --full              several files with --fail-above: list every file's findings
  --max-growth <n>    how much longer the rewrite may be (default 1.1, 1.15 for strings)
  --strict            a warning fails the run too
  --name <name>       the snapshot to use (default main)
  --force             replace a saved snapshot (begin), or write despite errors (apply)
  --allow-outside     a saved file outside the working folder is meant
  --offset <n>        start at this string
  --limit <n>         list this many strings
  --out <file>        write the strings to a file
  --write             save the file (without it, a dry run)
  --chunk <words>     words per chunk (default 1200)
  --min <words>       the shortest chunk worth making (default 250)
  -h, --help          show help
  --version           show the version

Exit codes: 0 ok, 1 a gate failed, 2 usage error.
Only check, finish, apply, demo and lint --fail-above can fail a gate."#;

const LINT_HELP: &str = r#"100x text lint: Score padding, stock phrases and clarity. Read-only: it does not rewrite.

Usage
  100x text lint <file|dir|-> ...
  Give "-" to read text from stdin: pbpaste | 100x text lint - --profile docs
  Text with no file name is read as UI strings or prose by its shape. --profile docs forces prose.

Options
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --format <name>     auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>     csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings       also use strings that look like code, paths or ids
  --json              machine-readable output (a list when there are several files)
  --max <n>           findings to list per file (0 = all)
  --fail-above <n>    exit 1 when a slop score is above this
  --summary           several files: print only the table of scores
  --full              several files with --fail-above: list every file's findings
  -h, --help          show this help

Example
  100x text lint README.md

Exits 1 only with --fail-above. A usage error exits 2.
Run "100x text --help" for every command."#;

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let Some((command, rest)) = argv.split_first() else {
        ctx.say(USAGE);
        return Ok(0);
    };
    match command.as_str() {
        "lint" => run_lint(ctx, rest),
        "--help" | "-h" | "help" => {
            ctx.say(USAGE);
            Ok(0)
        }
        "--version" | "-v" => {
            ctx.say("0.1.0");
            Ok(0)
        }
        name => Err(Fail::new(format!(
            "100x text {name} is not built into this version of Distill yet."
        ))),
    }
}

fn run_lint(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(LINT_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[
        ("profile", true),
        ("level", true),
        ("format", true),
        ("column", true),
        ("all-strings", false),
        ("json", false),
        ("max", true),
        ("fail-above", true),
        ("summary", false),
        ("full", false),
    ];
    let parsed = args::parse(argv, OPTIONS, true)?;
    if parsed.positionals.is_empty() {
        return Err(Fail::code(
            2,
            "lint needs a file, a directory or \"-\" for stdin",
        ));
    }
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
    let level = pick(
        parsed.value("level"),
        profiles::LEVEL_NAMES,
        "standard",
        "level",
    )?;
    let format = pick(
        parsed.value("format"),
        &["auto", "prose", "lines", "json", "kv", "csv", "xml"],
        "auto",
        "format",
    )?;
    let column = parsed.value("column").map(str::to_owned);
    let all_strings = parsed.flag("all-strings");
    let _ = (&column, all_strings);
    let json = parsed.flag("json");
    let summary = parsed.flag("summary");
    let full = parsed.flag("full");
    let max = match parsed.value("max") {
        Some(value) => number_flag(value, "max", 0.0)?,
        None => 25.0,
    };
    let fail_above = match parsed.value("fail-above") {
        Some(value) => Some(number_flag(value, "fail-above", 0.0)?),
        None => None,
    };
    if fail_above.is_some()
        && parsed
            .value("fail-above")
            .is_some_and(|value| number_flag(value, "fail-above", 0.0).is_err())
    {
        return Err(Fail::code(2, "--fail-above needs a number"));
    }
    let files = if parsed.positionals.iter().any(|path| path == "-") {
        vec!["-".to_owned()]
    } else {
        collect_files(&parsed.positionals)?
    };
    if files.is_empty() {
        let named = parsed
            .positionals
            .iter()
            .map(|path| format!("\"{path}\""))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Fail::code(
            2,
            format!("no files to lint in {named}. Add a file, or name a folder that holds one."),
        ));
    }
    let mut reports = Vec::new();
    for file in &files {
        if file != "-"
            && let Some(extension) = structured_extension(file)
        {
            return Err(Fail::new(format!(
                "100x text lint does not read {extension} files in this version of Distill yet."
            )));
        }
        let source = read_source(file)?;
        let options = LintOptions {
            profile: if profile == "auto" {
                None
            } else {
                Some(profile.clone())
            },
            level: Some(level.clone()),
            format: if format == "auto" {
                None
            } else {
                Some(format.clone())
            },
            file: if file == "-" {
                None
            } else {
                Some(file.clone())
            },
        };
        reports.push(lint_source(&source, &options));
    }
    if json {
        let text = if reports.len() == 1 {
            serde_json::to_string_pretty(&reports[0])
        } else {
            serde_json::to_string_pretty(&reports)
        }
        .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
        return Ok(0);
    }
    if summary && reports.len() < 2 {
        return Err(Fail::code(
            2,
            "--summary is for several files: it prints the table and leaves out each file's findings",
        ));
    }
    if reports.len() > 1 {
        ctx.say(format!("{}\n", format_summary_table(&reports)));
    }
    if summary {
        return Ok(exit_for(&reports, fail_above));
    }
    let limit = if full { None } else { fail_above };
    let detailed: Vec<&model::Report> = if reports.len() > 1 {
        reports
            .iter()
            .filter(|report| worth(report, limit))
            .collect()
    } else {
        reports.iter().collect()
    };
    for (index, report) in detailed.iter().enumerate() {
        ctx.say(format!(
            "{}\n",
            format_lint(report, max as usize, index == 0)
        ));
    }
    let skipped = reports.len() - detailed.len();
    if skipped > 0 {
        if let Some(limit) = limit {
            ctx.say(format!(
                "{} within the limit of {}, so their findings are not listed. Add --full to list them, or run lint on one file.\n",
                counted(skipped, "file"),
                js_number(limit)
            ));
        } else {
            ctx.say(format!(
                "{} had no findings, and the scores are in the table above. Run lint on one file to see its detail.\n",
                counted(skipped, "file")
            ));
        }
    }
    Ok(exit_for(&reports, fail_above))
}

fn worth(report: &model::Report, limit: Option<f64>) -> bool {
    match limit {
        Some(limit) => report.scores.slop.0 > limit,
        None => !report.findings.is_empty() || report.left_out.0 > 0.0 || !report.english,
    }
}

fn exit_for(reports: &[model::Report], fail_above: Option<f64>) -> i32 {
    match fail_above {
        Some(limit) if reports.iter().any(|report| report.scores.slop.0 > limit) => 1,
        _ => 0,
    }
}

fn pick(value: Option<&str>, allowed: &[&str], fallback: &str, name: &str) -> Result<String, Fail> {
    let value = value.unwrap_or(fallback);
    if !allowed.contains(&value) {
        return Err(Fail::code(
            2,
            format!(
                "--{name} must be one of: {} (got \"{value}\")",
                allowed.join(", ")
            ),
        ));
    }
    Ok(value.to_owned())
}

fn number_flag(value: &str, name: &str, min: f64) -> Result<f64, Fail> {
    match value.parse::<f64>() {
        Ok(number) if number.is_finite() && number >= min => Ok(number),
        _ => Err(Fail::code(
            2,
            format!("--{name} must be a number of at least {}", js_number(min)),
        )),
    }
}

const SKIP_DIRS: &[&str] = &["node_modules", ".git", ".unslop", "out", "dist", "build"];
const PROSE_EXTENSIONS: &[&str] = &["md", "mdx", "markdown", "txt", "rst", "adoc"];
const STRUCTURED_EXTENSIONS: &[&str] = &[
    "json",
    "jsonc",
    "arb",
    "xcstrings",
    "csv",
    "tsv",
    "xml",
    "strings",
    "properties",
    "icu",
];

fn prose_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| PROSE_EXTENSIONS.contains(&extension.to_lowercase().as_str()))
}

fn structured_extension(path: &str) -> Option<String> {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_lowercase();
    if STRUCTURED_EXTENSIONS.contains(&extension.as_str()) {
        Some(format!(".{extension}"))
    } else {
        None
    }
}

fn collect_files(paths: &[String]) -> Result<Vec<String>, Fail> {
    let mut files = Vec::new();
    for path in paths {
        visit(Path::new(path), true, &mut files)?;
    }
    Ok(files)
}

fn visit(path: &Path, explicit: bool, files: &mut Vec<String>) -> Result<(), Fail> {
    let metadata = std::fs::metadata(path).map_err(|error| path_error(path, error))?;
    if metadata.is_dir() {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(path).map_err(|error| path_error(path, error))? {
            let entry = entry.map_err(|error| path_error(path, error))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        for name in names {
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            visit(&path.join(&name), false, files)?;
        }
    } else if explicit || prose_path(path) {
        files.push(path.to_string_lossy().into_owned());
    }
    Ok(())
}

fn path_error(path: &Path, error: std::io::Error) -> Fail {
    if error.kind() == std::io::ErrorKind::NotFound {
        Fail::code(2, format!("no such file: {}", path.display()))
    } else {
        Fail::from(error)
    }
}

fn read_source(path: &str) -> Result<String, Fail> {
    if path == "-" {
        let mut source = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut source).map_err(Fail::from)?;
        Ok(source)
    } else {
        std::fs::read_to_string(path).map_err(Fail::from)
    }
}
