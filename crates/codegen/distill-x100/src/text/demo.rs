// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x text demo`: a padded text, its plain rewrite, and a check that
//! catches a sabotaged copy (upstream `runDemo`).

use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::check::{CheckOptions, check_rewrite, format_check};
use super::lint::{LintOptions, lint_source};
use super::model::Num;
use super::text::js_number;
use super::{no_arguments, parse_command};
use crate::gallery::page::shell_word;
use crate::{CmdResult, Ctx, Fail};

const DEMO_HELP: &str = r#"100x text demo: Show a padded text, its plain rewrite, a passing check and a sabotaged copy that fails.

Usage
  100x text demo

Options
  --json              machine-readable output
  -h, --help          show this help

Example
  100x text demo

Exits 1 if the check no longer behaves as the demo shows. A usage error exits 2.
Run "100x text --help" for every command."#;

const PADDED: &str = include_str!("../../upstream/vendor/unslop-text/references/demo/padded.demo");
const PLAIN: &str = include_str!("../../upstream/vendor/unslop-text/references/demo/plain.demo");
const SABOTAGED: &str =
    include_str!("../../upstream/vendor/unslop-text/references/demo/sabotaged.demo");

fn write_demo(ctx: &Ctx<'_>) -> Result<PathBuf, Fail> {
    let folder = ctx.global.join("text-demo");
    std::fs::create_dir_all(&folder).map_err(Fail::from)?;
    for (name, text) in [
        ("padded.demo", PADDED),
        ("plain.demo", PLAIN),
        ("sabotaged.demo", SABOTAGED),
    ] {
        let path = folder.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            std::fs::write(&path, text).map_err(Fail::from)?;
        }
    }
    Ok(folder)
}

fn components(path: &Path) -> Vec<Component<'_>> {
    path.components().collect()
}

/// `path.relative(base, target)` for two absolute paths, without touching the
/// process cwd.
fn relative_path(base: &Path, target: &Path) -> Option<String> {
    let base = dunce::canonicalize(base).ok()?;
    let target = dunce::canonicalize(target).ok()?;
    let base_parts = components(&base);
    let target_parts = components(&target);
    let mut shared = 0usize;
    while shared < base_parts.len()
        && shared < target_parts.len()
        && base_parts[shared] == target_parts[shared]
    {
        shared += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in shared..base_parts.len() {
        parts.push("..".to_owned());
    }
    for part in &target_parts[shared..] {
        parts.push(part.as_os_str().to_string_lossy().into_owned());
    }
    Some(parts.join("/"))
}

#[derive(Serialize)]
struct CheckJson {
    ok: bool,
    errors: usize,
    warnings: usize,
}

#[derive(Serialize)]
struct SabotagedJson {
    ok: bool,
    errors: Vec<String>,
}

#[derive(Serialize)]
struct DemoJson {
    worked: bool,
    slop: [Num; 2],
    rewrite: CheckJson,
    sabotaged: SabotagedJson,
}

fn quote(text: &str) -> String {
    text.split('\n')
        .map(|line| format!("  | {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn run_demo(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        ctx.say(DEMO_HELP);
        return Ok(0);
    }
    let parsed = parse_command("demo", argv, &[("json", false)])?;
    super::check_stdin_twice("demo", &parsed.positionals)?;
    no_arguments("demo", &parsed.positionals)?;
    let folder = write_demo(ctx)?;
    let read = |name: &str| -> Result<String, Fail> {
        std::fs::read_to_string(folder.join(name))
            .map(|text| text.trim_end().to_owned())
            .map_err(Fail::from)
    };
    let padded = read("padded.demo")?;
    let plain = read("plain.demo")?;
    let sabotaged = read("sabotaged.demo")?;
    let options = CheckOptions {
        profile: Some("docs".to_owned()),
        level: None,
        format: None,
        file: Some("rate-limits.md".to_owned()),
        max_growth: None,
        ..Default::default()
    };
    let lint_options = || LintOptions {
        profile: Some("docs".to_owned()),
        level: None,
        format: None,
        file: Some("rate-limits.md".to_owned()),
        ..Default::default()
    };
    let before = lint_source(&padded, &lint_options()).map_err(Fail::new)?;
    let after = lint_source(&plain, &lint_options()).map_err(Fail::new)?;
    let good = check_rewrite(&padded, &plain, &options);
    let bad = check_rewrite(&padded, &sabotaged, &options);
    let worked = good.ok && !bad.ok;
    if parsed.flag("json") {
        let value = DemoJson {
            worked,
            slop: [before.scores.slop, after.scores.slop],
            rewrite: CheckJson {
                ok: good.ok,
                errors: good.errors.len(),
                warnings: good.warnings.len(),
            },
            sabotaged: SabotagedJson {
                ok: bad.ok,
                errors: bad.errors.iter().map(|error| error.code.clone()).collect(),
            },
        };
        let text =
            serde_json::to_string_pretty(&value).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(super::in_our_words(&text));
        return Ok(if worked { 0 } else { 1 });
    }
    let score = |report: &super::model::Report| {
        format!(
            "slop {} per 1,000 words, {}",
            js_number(report.scores.slop.0),
            report.scores.slop_band
        )
    };
    let program = "100x text";
    let near = relative_path(&ctx.cwd, &folder).unwrap_or_default();
    let folder_word = if near.is_empty() {
        None
    } else if near.starts_with("..") {
        Some(folder.to_string_lossy().into_owned())
    } else {
        Some(near)
    };
    let mut lines = vec![
        "A padded text, its plain rewrite, and a check that its facts held.".to_owned(),
        String::new(),
        format!("BEFORE   {}", score(&before)),
        quote(&padded),
        String::new(),
        format!("AFTER    {}", score(&after)),
        quote(&plain),
        String::new(),
    ];
    if let Some(folder) = folder_word {
        lines.push(format!("$ cd {}", shell_word(&folder)));
    }
    lines.push(format!(
        "$ {program} check padded.demo plain.demo --profile docs"
    ));
    lines.push(format_check(
        &good,
        "padded.demo",
        "plain.demo",
        6,
        false,
        true,
    ));
    lines.push(String::new());
    lines.push(
        "SABOTAGED  the same rewrite with one number changed and one \"not\" dropped".to_owned(),
    );
    lines.push(quote(&sabotaged));
    lines.push(String::new());
    lines.push(format!(
        "$ {program} check padded.demo sabotaged.demo --profile docs"
    ));
    lines.push(format_check(
        &bad,
        "padded.demo",
        "sabotaged.demo",
        6,
        false,
        true,
    ));
    lines.push(String::new());
    lines.push(
        "check reads numbers, names, code, links, negations, hedges and conditions. It cannot judge tone or meaning, so a person still reads the result."
            .to_owned(),
    );
    ctx.say(super::in_our_words(&lines.join("\n")));
    Ok(if worked { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_output_matches_the_upstream_run() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let folder = global.join("text-demo");
        std::fs::create_dir_all(&folder).expect("demo folder");
        let mut out = Vec::new();
        let mut err = Vec::new();
        {
            let mut ctx = Ctx {
                cwd: folder.clone(),
                global,
                out: &mut out,
                err: &mut err,
            };
            assert_eq!(run_demo(&mut ctx, &[]).expect("demo runs"), 0);
        }
        let printed = String::from_utf8(out).expect("utf8");
        assert_eq!(printed, include_str!("fixtures/demo.txt"));
        assert!(err.is_empty());
    }

    #[test]
    fn demo_json_reports_the_sabotaged_codes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ctx = Ctx {
            cwd: temp.path().to_path_buf(),
            global: temp.path().join("global"),
            out: &mut out,
            err: &mut err,
        };
        let argv = ["--json".to_owned()];
        assert_eq!(run_demo(&mut ctx, &argv).expect("demo runs"), 0);
        let value: serde_json::Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(value["worked"], true);
        assert_eq!(value["sabotaged"]["errors"][0], "number-missing");
        assert_eq!(value["sabotaged"]["errors"][1], "number-added");
    }
}
