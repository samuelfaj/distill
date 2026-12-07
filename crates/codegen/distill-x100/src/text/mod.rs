// Modified for Distill by Samuel Fajreldines, 2026.
//! The writing checks of unslop-text, in Rust (`100x text`).

mod align;
mod apply;
mod audit;
mod changes;
mod check;
mod claims;
mod csv;
mod demo;
mod diff;
mod facts;
mod info;
mod json_source;
mod ledger;
mod lint;
mod markdown;
mod model;
mod moved;
mod plan;
mod profiles;
mod report;
mod rules;
mod snapshot;
mod strength;
mod strings_cmd;
mod structured;
#[allow(clippy::module_inception)]
mod text;
mod vocab;
mod voice;
mod voice_sheet;
mod xml;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use crate::{CmdResult, Ctx, Fail, args};

use check::{CheckOptions, check_rewrite, format_check};
pub(crate) use lint::{LintOptions, lint_source};
use report::{counted, format_lint, format_summary_table};
use snapshot::{Options as SnapshotOptions, format_begin, format_finish, snapshot_kept};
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

/// `100x text`: the unslop-text commands. A failure is printed with the
/// `100x text:` prefix the upstream tool's renamed companion prints.
pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    match dispatch(ctx, argv) {
        Err(fail) => {
            if argv.iter().any(|arg| arg == "--json") {
                let text =
                    serde_json::to_string_pretty(&serde_json::json!({ "error": fail.message }))
                        .unwrap_or_default();
                ctx.say(text);
            } else {
                ctx.warn(format!("100x text: {}", fail.message));
            }
            Ok(fail.code)
        }
        done => done,
    }
}

fn dispatch(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let Some((command, rest)) = argv.split_first() else {
        ctx.say(USAGE);
        return Ok(0);
    };
    match command.as_str() {
        "lint" => run_lint(ctx, rest),
        "check" => run_check(ctx, rest),
        "begin" => run_begin(ctx, rest),
        "finish" => run_finish(ctx, rest),
        "restore" => run_restore(ctx, rest),
        "claims" => ledger::run_claims(ctx, rest),
        "diff" => ledger::run_diff(ctx, rest),
        "voice" => voice_sheet::run_voice(ctx, rest),
        "plan" => plan::run_plan(ctx, rest),
        "words" => info::run_words(ctx, rest),
        "rules" => info::run_rules(ctx, rest),
        "profiles" => info::run_profiles(ctx, rest),
        "demo" => demo::run_demo(ctx, rest),
        "strings" => strings_cmd::run_strings(ctx, rest),
        "apply" => apply::run_apply(ctx, rest),
        "audit" => audit::run_audit(ctx, rest),
        "--help" | "-h" | "help" => {
            if !rest.is_empty() {
                return Err(Fail::code(2, "help takes no arguments"));
            }
            ctx.say(USAGE);
            Ok(0)
        }
        "--version" | "-v" => {
            ctx.say("0.1.0");
            Ok(0)
        }
        name => Err(Fail::code(
            2,
            format!(
                "unknown command \"{name}\". Try: lint, check, claims, diff, voice, begin, finish, restore, strings, apply, audit, plan, words, rules, profiles, demo"
            ),
        )),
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
    let parsed = parse_command("lint", argv, OPTIONS)?;
    if parsed.positionals.is_empty() {
        return Err(Fail::code(
            2,
            "lint needs a file, a directory or \"-\" for stdin",
        ));
    }
    check_stdin_twice("lint", &parsed.positionals)?;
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
        return Err(Fail::code(2, no_files_message(&parsed.positionals)));
    }
    let mut reports = Vec::new();
    for file in &files {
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
            all_strings,
            column: column.clone(),
        };
        reports.push(lint_source(&source, &options).map_err(|message| {
            Fail::code(
                2,
                format!(
                    "{}: {message}",
                    if file == "-" { "stdin" } else { file.as_str() }
                ),
            )
        })?);
    }
    if json {
        let text = if reports.len() == 1 {
            serde_json::to_string_pretty(&reports[0])
        } else {
            serde_json::to_string_pretty(&reports)
        }
        .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
        return Ok(exit_for(&reports, fail_above));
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

const CHECK_HELP: &str = r#"100x text check: Check that a rewrite kept the numbers, names, code, links and placeholders.

Usage
  100x text check <before> <after>

Options
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --format <name>     auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>     csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings       also use strings that look like code, paths or ids
  --json              machine-readable output
  --max <n>           how many findings to list (default 12)
  --max-growth <n>    how much longer the rewrite may be (default 1.1, 1.15 for strings)
  --strict            a warning fails the run too
  -h, --help          show this help

Example
  100x text check old.md new.md

Exits 1 when it finds an error (with --strict, a warning too). A usage error exits 2.
Run "100x text --help" for every command."#;

const BEGIN_HELP: &str = r#"100x text begin: Save the originals before you edit.

Usage
  100x text begin <file|dir> ...

Options
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --format <name>     auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>     csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings       also use strings that look like code, paths or ids
  --json              machine-readable output
  --name <name>       the snapshot to use (default main)
  --force             replace an existing snapshot (this discards the saved originals)
  -h, --help          show this help

Example
  100x text begin docs/

Exits 0 when it saved them. A usage error exits 2.
Run "100x text --help" for every command."#;

const FINISH_HELP: &str = r#"100x text finish: Check every saved file against its original.

Usage
  100x text finish

Options
  --profile <name>    auto (default), ui, docs, article, message, marketing, narrative
  --level <name>      light, standard, strict (default standard)
  --format <name>     auto (default), prose, lines, json, kv, csv, xml (Android strings.xml)
  --column <name>     csv and tsv: the column to use (default: the English one; a number counts)
  --all-strings       also use strings that look like code, paths or ids
  --json              machine-readable output
  --name <name>       the snapshot to use (default main)
  --strict            a warning fails the run too
  --max <n>           how many findings to list per file (default 5)
  --allow-outside     a saved file outside the working folder is meant
  -h, --help          show this help

Example
  100x text finish

Exits 1 when a file fails or is missing (with --strict, a warning too). A usage error exits 2.
Run "100x text --help" for every command."#;

const RESTORE_HELP: &str = r#"100x text restore: Put saved originals back.

Usage
  100x text restore <file|all>

Options
  --json              machine-readable output
  --name <name>       the snapshot to use (default main)
  --allow-outside     a saved file outside the working folder is meant
  -h, --help          show this help

Example
  100x text restore all

Exits 0 when it restored them. A usage error exits 2.
Run "100x text --help" for every command."#;

const PROFILE_NAMES: &[&str] = &["ui", "docs", "article", "message", "marketing", "narrative"];
const FORMATS: &[&str] = &["auto", "prose", "lines", "json", "kv", "csv", "xml"];

#[derive(Default)]
pub(crate) struct ParsedArgs {
    positionals: Vec<String>,
    flags: HashMap<String, Option<String>>,
}

impl ParsedArgs {
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.flags.get(name).and_then(|value| value.as_deref())
    }

    pub(crate) fn flag(&self, name: &str) -> bool {
        matches!(self.flags.get(name), Some(value) if value.as_deref() != Some(""))
    }
}

pub(crate) fn parse_command(
    command: &str,
    argv: &[String],
    options: &[(&'static str, bool)],
) -> Result<ParsedArgs, Fail> {
    let mut parsed = ParsedArgs::default();
    let mut index = 0usize;
    while let Some(arg) = argv.get(index) {
        index += 1;
        if arg == "-" {
            parsed.positionals.push(arg.clone());
            continue;
        }
        if let Some(body) = arg.strip_prefix("--") {
            let (name, inline) = match body.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (body, None),
            };
            let Some((_, takes_value)) = options.iter().find(|(option, _)| *option == name) else {
                let known = options
                    .iter()
                    .map(|(option, _)| format!("--{option}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let takes = if known.is_empty() {
                    "It takes no options".to_owned()
                } else {
                    format!("Its options: {known}")
                };
                return Err(Fail::code(
                    2,
                    format!("{command} does not take --{name}. {takes}"),
                ));
            };
            if *takes_value {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        let next = argv
                            .get(index)
                            .ok_or_else(|| Fail::code(2, format!("--{name} needs a value")))?;
                        index += 1;
                        next.clone()
                    }
                };
                parsed.flags.insert(name.to_owned(), Some(value));
            } else {
                parsed.flags.insert(name.to_owned(), inline);
            }
            continue;
        }
        parsed.positionals.push(arg.clone());
    }
    Ok(parsed)
}

pub(crate) fn check_stdin_twice(command: &str, positionals: &[String]) -> Result<(), Fail> {
    if positionals.iter().filter(|path| *path == "-").count() > 1 {
        return Err(Fail::code(
            2,
            format!(
                "{command} cannot read stdin twice. Save one of the texts to a file and give \"-\" for the other"
            ),
        ));
    }
    Ok(())
}

pub(crate) fn no_arguments(command: &str, positionals: &[String]) -> Result<(), Fail> {
    match positionals.first() {
        Some(first) => Err(Fail::code(
            2,
            format!("{command} takes no arguments, but got \"{first}\""),
        )),
        None => Ok(()),
    }
}

const PRINTED_COMMANDS: &str = "lint|voice|plan|audit|check|claims|diff|begin|finish|restore|strings|apply|words|rules|profiles|demo|<command>";

/// The names the upstream 100x wrapper respells in the tool's output.
pub(crate) fn in_our_words(text: &str) -> String {
    static ABOUT: OnceLock<Regex> = OnceLock::new();
    static HELP: OnceLock<Regex> = OnceLock::new();
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    static PROGRAM: OnceLock<Regex> = OnceLock::new();
    let about = ABOUT.get_or_init(|| {
        Regex::new(&format!(
            r"(^|[^A-Za-z0-9_./-])unslop ((?:{PRINTED_COMMANDS}))([^A-Za-z0-9_-]|$)"
        ))
        .unwrap()
    });
    let text = about
        .replace_all(text, |caps: &regex::Captures<'_>| {
            format!("{}100x text {}{}", &caps[1], &caps[2], &caps[3])
        })
        .into_owned();
    let help = HELP.get_or_init(|| {
        Regex::new(r"(^|[^A-Za-z0-9_./-])unslop( --help)([^A-Za-z0-9_-]|$)").unwrap()
    });
    let text = help
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!("{}100x text{}{}", &caps[1], &caps[2], &caps[3])
        })
        .into_owned();
    let script = SCRIPT.get_or_init(|| {
        Regex::new(&format!(
            r#"node (?:'[^'\n]*[\\/]unslop\.mjs'|"[^"\n]*[\\/]unslop\.mjs"|\S*[\\/]unslop\.mjs) ((?:{PRINTED_COMMANDS}))([^A-Za-z0-9_-]|$)"#
        ))
        .unwrap()
    });
    let text = script
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!("100x text {}{}", &caps[1], &caps[2])
        })
        .into_owned();
    let prefix = PREFIX.get_or_init(|| Regex::new(r"(?m)^unslop(: )").unwrap());
    let text = prefix.replace_all(&text, "100x text$1").into_owned();
    let program = PROGRAM.get_or_init(|| Regex::new(r"^unslop( [a-z])").unwrap());
    program.replace(&text, "100x text$1").into_owned()
}

pub(crate) fn parse_number(value: &str) -> Option<f64> {
    let text = value.trim();
    if text.is_empty() {
        return Some(0.0);
    }
    let lower = text.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix)
                .ok()
                .map(|value| value as f64);
        }
    }
    text.parse::<f64>().ok()
}

pub(crate) fn number_option(
    value: Option<&str>,
    name: &str,
    fallback: Option<f64>,
    min: f64,
) -> Result<Option<f64>, Fail> {
    let Some(value) = value else {
        return Ok(fallback);
    };
    match parse_number(value) {
        Some(number) if number.is_finite() && number >= min => Ok(Some(number)),
        _ => Err(Fail::code(
            2,
            format!("--{name} must be a number of at least {}", js_number(min)),
        )),
    }
}

fn common_options(parsed: &ParsedArgs) -> Result<SnapshotOptions, Fail> {
    let profiles_allowed: Vec<&str> = std::iter::once("auto")
        .chain(PROFILE_NAMES.iter().copied())
        .collect();
    let profile = pick(
        parsed.value("profile"),
        &profiles_allowed,
        "auto",
        "profile",
    )?;
    let level = pick(
        parsed.value("level"),
        profiles::LEVEL_NAMES,
        "standard",
        "level",
    )?;
    let format = pick(parsed.value("format"), FORMATS, "auto", "format")?;
    Ok(SnapshotOptions {
        profile: (profile != "auto").then_some(profile),
        level: Some(level),
        format: (format != "auto").then_some(format),
        column: parsed.value("column").map(str::to_owned),
    })
}

fn read_pair(base: &Path, before: &str, after: &str) -> Result<(String, String), Fail> {
    Ok((read_source_in(base, before)?, read_source_in(base, after)?))
}

fn run_check(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(CHECK_HELP);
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
        ("max-growth", true),
        ("strict", false),
    ];
    let parsed = parse_command("check", argv, OPTIONS)?;
    check_stdin_twice("check", &parsed.positionals)?;
    if parsed.positionals.len() != 2 {
        return Err(Fail::code(
            2,
            "check needs exactly two files: <before> <after>",
        ));
    }
    let before_path = &parsed.positionals[0];
    let after_path = &parsed.positionals[1];
    let max_growth = number_option(parsed.value("max-growth"), "max-growth", None, 0.01)?;
    let common = common_options(&parsed)?;
    let file = if before_path == "-" {
        after_path.clone()
    } else {
        before_path.clone()
    };
    let (before, after) = read_pair(&ctx.cwd, before_path, after_path)?;
    let result = check_rewrite(
        &before,
        &after,
        &CheckOptions {
            profile: common.profile.clone(),
            level: common.level.clone(),
            format: common.format.clone(),
            file: Some(file),
            column: common.column.clone(),
            max_growth,
        },
    );
    if parsed.flag("json") {
        let text =
            serde_json::to_string_pretty(&result).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        let max = number_option(parsed.value("max"), "max", Some(12.0), 0.0)?;
        ctx.say(format_check(
            &result,
            before_path,
            after_path,
            max.unwrap_or(12.0) as usize,
            parsed.flag("strict"),
            true,
        ));
    }
    if !result.ok {
        return Ok(1);
    }
    if parsed.flag("strict") && !result.warnings.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

fn no_files_message(paths: &[String]) -> String {
    let named = paths
        .iter()
        .map(|path| format!("\"{path}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "no text files found in {named}. A folder search takes .md, .mdx, .markdown, .txt, .rst, .adoc files. Name any other file, such as locales/en.json, by itself"
    )
}

fn run_begin(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(BEGIN_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[
        ("profile", true),
        ("level", true),
        ("format", true),
        ("column", true),
        ("all-strings", false),
        ("json", false),
        ("name", true),
        ("force", false),
    ];
    let parsed = parse_command("begin", argv, OPTIONS)?;
    check_stdin_twice("begin", &parsed.positionals)?;
    if parsed.positionals.is_empty() {
        return Err(Fail::code(2, "begin needs at least one file or directory"));
    }
    let files = collect_files_in(&ctx.cwd, &parsed.positionals)?;
    if files.is_empty() {
        return Err(Fail::code(2, no_files_message(&parsed.positionals)));
    }
    let options = common_options(&parsed)?;
    let name = parsed.value("name").unwrap_or("main");
    let result = snapshot::begin(
        &ctx.cwd,
        &files,
        name,
        parsed.flag("force"),
        &options,
        chrono::Utc::now(),
    )?;
    if parsed.flag("json") {
        let text =
            serde_json::to_string_pretty(&result).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        ctx.say(format_begin(&result));
    }
    Ok(0)
}

fn run_finish(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(FINISH_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[
        ("profile", true),
        ("level", true),
        ("format", true),
        ("column", true),
        ("all-strings", false),
        ("json", false),
        ("name", true),
        ("strict", false),
        ("max", true),
        ("allow-outside", false),
    ];
    let parsed = parse_command("finish", argv, OPTIONS)?;
    check_stdin_twice("finish", &parsed.positionals)?;
    if let Some(first) = parsed.positionals.first() {
        return Err(Fail::code(
            2,
            format!("finish takes no arguments, but got \"{first}\""),
        ));
    }
    let common = common_options(&parsed)?;
    let name = parsed.value("name").unwrap_or("main");
    let report = snapshot::finish(&ctx.cwd, name, parsed.flag("allow-outside"), &common)?;
    if parsed.flag("json") {
        let text = serde_json::to_string_pretty(&report.to_value())
            .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        let max = number_option(parsed.value("max"), "max", Some(5.0), 0.0)?;
        ctx.say(format_finish(
            &report,
            max.unwrap_or(5.0) as usize,
            parsed.flag("strict"),
        ));
    }
    let failed = report
        .results
        .iter()
        .any(|result| result.status == "FAIL" || result.status == "MISSING");
    let warned = report.results.iter().any(|result| result.status == "WARN");
    if failed || (parsed.flag("strict") && warned) {
        return Ok(1);
    }
    Ok(0)
}

fn run_restore(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(RESTORE_HELP);
        return Ok(0);
    }
    const OPTIONS: &[args::Opt] = &[("json", false), ("name", true), ("allow-outside", false)];
    let parsed = parse_command("restore", argv, OPTIONS)?;
    check_stdin_twice("restore", &parsed.positionals)?;
    if parsed.positionals.len() != 1 {
        return Err(Fail::code(2, "restore needs one file, or \"all\""));
    }
    let name = parsed.value("name").unwrap_or("main");
    let restored = snapshot::restore(
        &ctx.cwd,
        &parsed.positionals[0],
        name,
        parsed.flag("allow-outside"),
    )?;
    if parsed.flag("json") {
        let mut map = serde_json::Map::new();
        map.insert(
            "restored".to_owned(),
            serde_json::Value::Array(
                restored
                    .iter()
                    .map(|path| serde_json::Value::String(path.clone()))
                    .collect(),
            ),
        );
        let text = serde_json::to_string_pretty(&serde_json::Value::Object(map))
            .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        for path in &restored {
            ctx.say(format!("restored {path}"));
        }
        ctx.say(snapshot_kept(name));
    }
    Ok(0)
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

pub(crate) fn pick(
    value: Option<&str>,
    allowed: &[&str],
    fallback: &str,
    name: &str,
) -> Result<String, Fail> {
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
    match parse_number(value) {
        Some(number) if number.is_finite() && number >= min => Ok(number),
        _ => Err(Fail::code(
            2,
            format!("--{name} must be a number of at least {}", js_number(min)),
        )),
    }
}

const SKIP_DIRS: &[&str] = &["node_modules", ".git", ".unslop", "out", "dist", "build"];
const PROSE_EXTENSIONS: &[&str] = &["md", "mdx", "markdown", "txt", "rst", "adoc"];

fn prose_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| PROSE_EXTENSIONS.contains(&extension.to_lowercase().as_str()))
}

fn collect_files(paths: &[String]) -> Result<Vec<String>, Fail> {
    let mut files = Vec::new();
    for path in paths {
        visit(Path::new(path), true, &mut files)?;
    }
    Ok(files)
}

fn collect_files_in(base: &Path, paths: &[String]) -> Result<Vec<String>, Fail> {
    let mut files = Vec::new();
    for path in paths {
        let joined = base.join(path);
        std::fs::metadata(&joined).map_err(|error| path_error(Path::new(path), error))?;
        visit(&joined, true, &mut files)?;
    }
    Ok(files
        .into_iter()
        .map(|path| {
            Path::new(&path)
                .strip_prefix(base)
                .map_or(path.clone(), |relative| {
                    relative.to_string_lossy().into_owned()
                })
        })
        .collect())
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
        files.push(if explicit {
            path.to_string_lossy().into_owned()
        } else {
            display_path(path)
        });
    }
    Ok(())
}

fn display_path(path: &Path) -> String {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}

fn path_error(path: &Path, error: std::io::Error) -> Fail {
    if error.kind() == std::io::ErrorKind::NotFound {
        Fail::code(2, format!("no such file: {}", path.display()))
    } else {
        Fail::code(2, error.to_string())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

fn usage(message: impl Into<String>) -> Fail {
    Fail::code(2, message)
}

/// Reads a text file as upstream `readText` does: UTF-16 by its byte order
/// mark, otherwise UTF-8, and a usage error for anything a rewrite cannot keep.
pub(crate) fn read_text(path: &str) -> Result<(String, Encoding), Fail> {
    if path == "-" {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes)
            .map_err(|error| Fail::code(2, error.to_string()))?;
        return decode_text(bytes, "stdin");
    }
    read_text_at(Path::new(path), path)
}

fn read_text_at(actual: &Path, name: &str) -> Result<(String, Encoding), Fail> {
    if std::fs::metadata(actual).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(usage(format!(
            "{name} is a folder. Name one file, or use \"100x text begin {name}\" and \"100x text finish\" to check every file in it"
        )));
    }
    let bytes = std::fs::read(actual).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Fail::code(2, format!("no such file: {name}")),
        _ => Fail::code(2, error.to_string()),
    })?;
    decode_text(bytes, name)
}

fn decode_text(bytes: Vec<u8>, name: &str) -> Result<(String, Encoding), Fail> {
    let order = match bytes.first() {
        Some(0xff) if bytes.get(1) == Some(&0xfe) => Some(Encoding::Utf16Le),
        Some(0xfe) if bytes.get(1) == Some(&0xff) => Some(Encoding::Utf16Be),
        _ => None,
    };
    if let Some(encoding) = order {
        let mut units = Vec::with_capacity(bytes.len() / 2);
        let body = &bytes[2..];
        if !body.len().is_multiple_of(2) {
            return Err(usage(format!(
                "{name} starts like UTF-16 text but is not valid UTF-16. Convert it first, for example: iconv -f UTF-16 -t UTF-8 {name}"
            )));
        }
        for pair in body.chunks(2) {
            let value = if encoding == Encoding::Utf16Be {
                u16::from_be_bytes([pair[0], pair[1]])
            } else {
                u16::from_le_bytes([pair[0], pair[1]])
            };
            units.push(value);
        }
        return String::from_utf16(&units)
            .map(|text| (text, encoding))
            .map_err(|_| {
                usage(format!(
                    "{name} starts like UTF-16 text but is not valid UTF-16. Convert it first, for example: iconv -f UTF-16 -t UTF-8 {name}"
                ))
            });
    }
    if bytes.contains(&0) {
        return Err(usage(format!(
            "{name} looks like a binary file: it contains NUL bytes. Convert UTF-16 text without a byte order mark to UTF-8 first"
        )));
    }
    String::from_utf8(bytes)
        .map(|text| (text, Encoding::Utf8))
        .map_err(|_| {
            usage(format!(
                "{name} is not valid UTF-8, and a rewrite would corrupt it. Convert it first, for example: iconv -f latin1 -t utf-8 {name}"
            ))
        })
}

fn read_source(path: &str) -> Result<String, Fail> {
    read_text(path).map(|(text, _)| text)
}

pub(crate) fn read_source_in(base: &Path, path: &str) -> Result<String, Fail> {
    if path == "-" {
        return read_source(path);
    }
    read_text_at(&base.join(path), path).map(|(text, _)| text)
}

#[cfg(test)]
mod tests {
    use super::{collect_files, display_path, in_our_words, parse_number};
    use std::path::Path;

    #[test]
    fn lint_json_still_applies_fail_above() {
        let temp = tempfile::tempdir().expect("temp");
        let file = temp.path().join("padded.md");
        std::fs::write(&file, include_str!("fixtures/padded.demo")).expect("write");
        let file = file.to_str().expect("path");
        let (code, out, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "lint", file, "--json", "--fail-above", "0"],
        );
        assert_eq!(code, 1, "stderr: {err}");
        assert!(out.trim_start().starts_with('{'), "{out}");
        let (code, _, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "lint", file, "--json", "--fail-above", "1000"],
        );
        assert_eq!(code, 0, "stderr: {err}");
    }

    #[test]
    fn an_unknown_option_is_a_usage_error_in_the_upstream_words() {
        let temp = tempfile::tempdir().expect("temp");
        let (code, _, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "lint", "a.md", "--bogus"],
        );
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            err.contains("lint does not take --bogus. Its options: --profile, --level, --format, --column, --all-strings, --json, --max, --fail-above, --summary, --full"),
            "stderr: {err}"
        );
        let (code, out, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "strings", "a.json", "--json"],
        );
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            out.contains("\"error\": \"strings does not take --json. Its options: --format, --column, --all-strings, --offset, --limit, --out\""),
            "{out}"
        );
        let (code, _, err) =
            crate::cli::tests::run_in(temp.path(), temp.path(), &["text", "lint", "-", "-"]);
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            err.contains("lint cannot read stdin twice"),
            "stderr: {err}"
        );
    }

    #[test]
    fn a_boolean_flag_with_an_empty_value_is_false() {
        let temp = tempfile::tempdir().expect("temp");
        let file = temp.path().join("a.md");
        std::fs::write(&file, "Hello there.").expect("write");
        let (code, out, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "lint", file.to_str().expect("path"), "--json="],
        );
        assert_eq!(code, 0, "stderr: {err}");
        assert!(!out.trim_start().starts_with('{'), "{out}");
    }

    #[test]
    fn an_explicit_dot_slash_path_keeps_its_label() {
        let temp = tempfile::tempdir().expect("temp");
        std::fs::write(temp.path().join("a.md"), "Hello there.").expect("write");
        let dotted = format!("{}/./a.md", temp.path().display());
        let (code, out, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "lint", &dotted, "--json"],
        );
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("./a.md"), "{out}");
    }

    #[test]
    fn a_dot_path_search_labels_files_without_a_dot_slash() {
        let temp = tempfile::tempdir().expect("temp");
        std::fs::write(temp.path().join("a.md"), "Hello there.").expect("write");
        let dot = temp.path().join(".");
        let files = collect_files(&[dot.to_string_lossy().into_owned()]).expect("collect");
        let expected = temp.path().join("a.md").to_string_lossy().into_owned();
        assert_eq!(files, vec![expected]);
        assert_eq!(display_path(Path::new("./a.md")), "a.md");
    }

    #[test]
    fn every_command_refuses_stdin_twice() {
        let temp = tempfile::tempdir().expect("temp");
        for command in ["check", "begin", "finish", "restore"] {
            let (code, _, err) =
                crate::cli::tests::run_in(temp.path(), temp.path(), &["text", command, "-", "-"]);
            assert_eq!(code, 2, "{command}: stderr: {err}");
            assert!(
                err.contains(&format!("{command} cannot read stdin twice")),
                "{command}: stderr: {err}"
            );
        }
    }

    #[test]
    fn an_error_with_json_goes_to_stdout_as_json() {
        let temp = tempfile::tempdir().expect("temp");
        let (code, out, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "lint", "missing.md", "--json"],
        );
        assert_eq!(code, 2, "stderr: {err}");
        assert!(err.is_empty(), "stderr: {err}");
        assert_eq!(out, "{\n  \"error\": \"no such file: missing.md\"\n}\n");
    }

    #[test]
    fn a_missing_file_and_a_folder_are_usage_errors() {
        let temp = tempfile::tempdir().expect("temp");
        let (code, _, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["text", "check", "missing.md", "b.md"],
        );
        assert_eq!(code, 2, "stderr: {err}");
        assert!(err.contains("no such file: missing.md"), "stderr: {err}");
        std::fs::create_dir(temp.path().join("docs")).expect("dir");
        let (code, _, err) =
            crate::cli::tests::run_in(temp.path(), temp.path(), &["text", "check", "docs", "b.md"]);
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            err.contains("docs is a folder. Name one file, or use \"100x text begin docs\""),
            "stderr: {err}"
        );
    }

    #[test]
    fn number_flags_accept_the_values_number_accepts() {
        assert_eq!(parse_number(""), Some(0.0));
        assert_eq!(parse_number("  5 "), Some(5.0));
        assert_eq!(parse_number("0x10"), Some(16.0));
        assert_eq!(parse_number("0o10"), Some(8.0));
        assert_eq!(parse_number("0b10"), Some(2.0));
        assert_eq!(parse_number("-2.5"), Some(-2.5));
        assert_eq!(parse_number("Infinity"), Some(f64::INFINITY));
        assert_eq!(parse_number("abc"), None);
        assert_eq!(parse_number("0x"), None);
        let temp = tempfile::tempdir().expect("temp");
        let file = temp.path().join("padded.md");
        std::fs::write(&file, include_str!("fixtures/padded.demo")).expect("write");
        let file = file.to_str().expect("path");
        for max in ["0x10", " 5"] {
            let flag = format!("--max={max}");
            let (code, _, err) = crate::cli::tests::run_in(
                temp.path(),
                temp.path(),
                &["text", "lint", file, "--fail-above", "1000", &flag],
            );
            assert_eq!(code, 0, "{flag}: stderr: {err}");
        }
    }

    #[test]
    fn help_takes_no_arguments() {
        let temp = tempfile::tempdir().expect("temp");
        let (code, _, err) =
            crate::cli::tests::run_in(temp.path(), temp.path(), &["text", "help", "extra"]);
        assert_eq!(code, 2, "stderr: {err}");
        assert!(err.contains("help takes no arguments"), "stderr: {err}");
    }

    #[test]
    fn a_missing_begin_file_is_named_as_given() {
        let temp = tempfile::tempdir().expect("temp");
        let (code, _, err) =
            crate::cli::tests::run_in(temp.path(), temp.path(), &["text", "begin", "missing.md"]);
        assert_eq!(code, 2, "stderr: {err}");
        assert_eq!(
            err.trim(),
            "100x text: no such file: missing.md",
            "stderr: {err}"
        );
    }

    #[test]
    fn lint_names_the_extensions_a_folder_search_takes() {
        let temp = tempfile::tempdir().expect("temp");
        let empty = temp.path().join("empty");
        std::fs::create_dir(&empty).expect("dir");
        let empty = empty.to_str().expect("path");
        let (code, _, err) =
            crate::cli::tests::run_in(temp.path(), temp.path(), &["text", "lint", empty]);
        assert_eq!(code, 2, "stderr: {err}");
        assert!(
            err.contains(&format!(
                "no text files found in \"{empty}\". A folder search takes .md, .mdx, .markdown, .txt, .rst, .adoc files. Name any other file, such as locales/en.json, by itself"
            )),
            "{err}"
        );
    }

    #[test]
    fn prints_the_100x_name_where_upstream_names_itself() {
        assert_eq!(
            in_our_words("Run unslop lint README.md, then unslop --help."),
            "Run 100x text lint README.md, then 100x text --help."
        );
        assert_eq!(
            in_our_words("Run `node scripts/unslop.mjs words` for the tables."),
            "Run `100x text words` for the tables."
        );
        assert_eq!(
            in_our_words("unslop: no such file"),
            "100x text: no such file"
        );
        assert_eq!(
            in_our_words("A file named unslop.txt and a made-up unslopthing stay."),
            "A file named unslop.txt and a made-up unslopthing stay."
        );
    }
}
