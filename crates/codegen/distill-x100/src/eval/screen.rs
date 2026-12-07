// Modified for Distill by Samuel Fajreldines, 2026.
//! What a person reads in the terminal after `score` (upstream
//! `lib/eval/screen.mjs`).

use std::path::Path;

use serde_json::Value;

use super::tally::{pair_words, standing};
use super::words::{duration, plural, shell_path, wrap};

pub struct ScreenOptions<'a> {
    pub dir: &'a Path,
    pub written: Option<&'a Path>,
    pub asked: bool,
    pub closing: Option<String>,
}

fn array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn string(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}

pub fn bakeoff_screen(result: &Value, options: ScreenOptions<'_>) -> String {
    let bullets = |reasons: &[String]| -> Vec<String> {
        reasons
            .iter()
            .map(|reason| format!("  - {}", wrap(&format!("{reason}."), 96, "    ")))
            .collect()
    };
    let now = standing(result);
    let mut lines = vec![
        format!("Bake-off in {}", options.dir.display()),
        now.counts,
        format!("Verdict: {}", now.verdict),
    ];
    lines.extend(bullets(&now.bullets));
    if !now.cautions.is_empty() {
        lines.push("Caution:".to_owned());
        lines.extend(bullets(&now.cautions));
    }
    lines.push(String::new());
    let pairs = array(result.get("pairs"));
    if !pairs.is_empty() {
        let width = pairs
            .iter()
            .map(|pair| string(pair.get("id")).chars().count())
            .max()
            .unwrap_or(0);
        for pair in pairs {
            lines.push(format!(
                "{:width$}  {}: {}",
                string(pair.get("id")),
                string(pair.get("brief")),
                pair_words(pair)
            ));
        }
    } else {
        lines.push("No pair has both its verdicts yet.".to_owned());
    }
    let missing: Vec<String> = array(result.get("missing"))
        .iter()
        .map(|item| string(Some(item)))
        .collect();
    if !missing.is_empty() {
        let more = if missing.len() > 3 {
            format!(", and {}", plural(missing.len() - 3, "more folder"))
        } else {
            String::new()
        };
        lines.push(format!(
            "Next: judge {}{more}. `100x eval bakeoff status {}` lists them all and the command for each.",
            missing.iter().take(3).cloned().collect::<Vec<_>>().join(", "),
            shell_path(options.dir)
        ));
    }
    let controls = array(result.get("controls"));
    if !controls.is_empty() {
        lines.push(if result.get("judgeTrusted") == Some(&Value::Bool(true)) {
            "Controls: the judge passed both.".to_owned()
        } else {
            format!(
                "Controls: {}, so the judge is not trusted.",
                if controls
                    .iter()
                    .any(|control| control.get("pass") != Some(&Value::Bool(true)))
                {
                    "the judge failed one"
                } else {
                    "one is missing"
                }
            )
        });
    }
    let arms = array(result.get("arms"));
    let median = |arm: &Value| {
        result
            .get("minutes")
            .and_then(|minutes| minutes.get(string(Some(arm))))
            .and_then(|minutes| minutes.get("median"))
            .and_then(Value::as_f64)
    };
    if arms.len() >= 2
        && let (Some(a), Some(b)) = (median(&arms[0]), median(&arms[1]))
    {
        lines.push(format!(
            "Median time: {} {}, {} {}.",
            string(Some(&arms[0])),
            duration(a),
            string(Some(&arms[1])),
            duration(b)
        ));
    }
    lines.push(String::new());
    lines.push(options.closing.unwrap_or_else(|| match options.written {
        Some(written) => format!(
            "The whole report, with the interval, the models and the limits: {}",
            written.display()
        ),
        None if options.asked => {
            "Nothing was written, as --no-write asked. Run score without it to get report.md."
                .to_owned()
        }
        None => "The whole report could not be written here. Run score in a folder you can write to."
            .to_owned(),
    }));
    format!("{}\n", lines.join("\n"))
}
