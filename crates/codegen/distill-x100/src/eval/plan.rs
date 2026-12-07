// Modified for Distill by Samuel Fajreldines, 2026.
//! What a bake-off costs and what it can say, worked before the first helper
//! starts and while the judging runs (upstream `lib/eval/plan.mjs`).

use std::path::Path;

use regex::Regex;
use serde_json::Value;

use super::stats::sign_test;
use super::tally::{ALPHA, MIN_DECISIVE, ScoreOptions, score_bakeoff};
use super::words::{plural, to_fixed};

pub const SHIPPED_RUNS: &[&str] = &[];

fn value_u64(result: &Value, key: &str) -> u64 {
    result.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn wins(result: &Value, arm: &str) -> u64 {
    result
        .get("wins")
        .and_then(|wins| wins.get(arm))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// The fewest wins, out of this many decisive pairs, that the sign test calls
/// under ALPHA. None when no result of that many pairs can.
pub fn wins_needed(decisive: u64) -> Option<u64> {
    let mut wins = decisive / 2 + 1;
    while wins <= decisive {
        if sign_test(wins, decisive - wins) < ALPHA {
            return Some(wins);
        }
        wins += 1;
    }
    None
}

pub struct Reach {
    pub pending: u64,
    pub possible: Vec<String>,
}

/// Whether "ahead" can still be reached while some pairs are not judged.
pub fn reach(result: &Value) -> Reach {
    let real_pairs = value_u64(result, "realPairs");
    let judged = result
        .get("pairs")
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as u64;
    let pending = real_pairs.saturating_sub(judged);
    let arms: Vec<String> = result
        .get("arms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let mut possible = Vec::new();
    for arm in &arms {
        let Some(other) = arms.iter().find(|name| *name != arm) else {
            continue;
        };
        let wins_for = wins(result, arm) + pending;
        let losses = wins(result, other);
        if wins_for + losses >= MIN_DECISIVE
            && wins_for > losses
            && sign_test(wins_for, losses) < ALPHA
        {
            possible.push(arm.clone());
        }
    }
    Reach { pending, possible }
}

/// One line for `status` while judges are still to run.
pub fn reach_line(result: &Value) -> Option<String> {
    let Reach { pending, possible } = reach(result);
    if pending == 0 {
        return None;
    }
    let decisive = value_u64(result, "decisive");
    let judged = result
        .get("pairs")
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as u64;
    let so_far = format!(
        "{} in {} judged so far, {} left",
        plural(decisive as usize, "decisive pair"),
        plural(judged as usize, "pair"),
        plural(pending as usize, "pair")
    );
    if !possible.is_empty() {
        return Some(format!(
            "Reach: {so_far}. \"Ahead\" is still possible for {}.",
            possible.join(" or ")
        ));
    }
    Some(format!(
        "Reach: {so_far}. \"Ahead\" can no longer be reached, even if every pair left went one way. This is the time to stop judging and report \"not shown\", and to say it was stopped for that reason."
    ))
}

/// Status is asked in every state a folder can be in. When the score cannot be
/// worked out, status says nothing here.
pub fn reach_of(dir: &Path, global: &Path) -> Option<String> {
    score_bakeoff(
        dir,
        global,
        ScoreOptions {
            min_decisive: MIN_DECISIVE,
        },
    )
    .ok()
    .and_then(|result| reach_line(&result))
}

struct Rates {
    label: String,
    briefs: u64,
    arm_tokens: f64,
    arm_minutes: f64,
    judge_tokens: f64,
    judge_minutes: f64,
    judges: u64,
    decisive: u64,
    flips: u64,
    decisive_share: f64,
    arm_total: f64,
    judge_total: f64,
}

fn millis(value: Option<&Value>) -> f64 {
    value
        .and_then(Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.timestamp_millis() as f64)
        .unwrap_or(0.0)
}

fn sum(entries: &[&Value], field: &str) -> f64 {
    entries
        .iter()
        .map(|entry| entry.get(field).and_then(Value::as_f64).unwrap_or(0.0))
        .sum()
}

fn rates_of(dir: &Path, global: &Path) -> Option<Rates> {
    let text = std::fs::read_to_string(dir.join("runs.json")).ok()?;
    let runs: Value = serde_json::from_str(&text).ok()?;
    let result = score_bakeoff(
        dir,
        global,
        ScoreOptions {
            min_decisive: MIN_DECISIVE,
        },
    )
    .ok()?;
    let pairs = runs.as_object()?;
    let arms: Vec<&Value> = pairs
        .iter()
        .filter(|(key, _)| !key.starts_with("judge"))
        .map(|(_, run)| run)
        .collect();
    let mut judges: Vec<&Value> = pairs
        .iter()
        .filter(|(key, _)| key.starts_with("judge/"))
        .map(|(_, run)| run)
        .collect();
    judges.sort_by(|a, b| {
        a.get("finishedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .cmp(b.get("finishedAt").and_then(Value::as_str).unwrap_or(""))
    });
    let briefs = value_u64(&result, "realPairs");
    if briefs == 0 || judges.is_empty() {
        return None;
    }
    let arms_end = arms
        .iter()
        .map(|run| millis(run.get("finishedAt")))
        .fold(f64::NEG_INFINITY, f64::max);
    let judge_minutes =
        (millis(judges.last().and_then(|run| run.get("finishedAt"))) - arms_end) / 60_000.0;
    let date = Regex::new(r"bakeoff-(\d{4}-\d{2}-\d{2})")
        .expect("date")
        .captures(&dir.to_string_lossy())
        .and_then(|found| found.get(1))
        .map(|found| found.as_str().to_owned());
    let decisive = value_u64(&result, "decisive");
    Some(Rates {
        label: date.map_or_else(
            || "an earlier run".to_owned(),
            |date| format!("the run of {date}"),
        ),
        briefs,
        arm_tokens: sum(&arms, "tokens") / briefs as f64,
        arm_minutes: sum(&arms, "minutes") / briefs as f64,
        judge_tokens: sum(&judges, "tokens") / judges.len() as f64,
        judge_minutes: judge_minutes / judges.len() as f64,
        judges: judges.len() as u64,
        decisive,
        flips: value_u64(&result, "flips"),
        decisive_share: decisive as f64 / briefs as f64,
        arm_total: sum(&arms, "tokens"),
        judge_total: sum(&judges, "tokens"),
    })
}

fn millions(tokens: f64) -> String {
    format!("{}M", to_fixed(tokens / 1e6, 1))
}

fn hours(minutes: f64) -> String {
    if minutes < 90.0 {
        format!("{} minutes", minutes.round() as i64)
    } else {
        format!("{} hours", to_fixed(minutes / 60.0, 1))
    }
}

fn cap(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The paragraph `init` prints: runs, tokens, time, and how many decisive pairs
/// to expect at the rate of the largest run on record.
pub fn plan_text(briefs: u64, dir: Option<&Path>, global: &Path) -> String {
    let arms = briefs * 2;
    let judges = (briefs + 2) * 2;
    let head = format!(
        "Plan. {} mean {} and {}, one helper at a time.",
        plural(briefs as usize, "brief"),
        plural(arms as usize, "arm run"),
        plural(judges as usize, "judge run")
    );
    let mut known: Vec<Rates> = dir
        .map(|dir| vec![rates_of(dir, global)])
        .unwrap_or_else(|| {
            SHIPPED_RUNS
                .iter()
                .map(|dir| rates_of(Path::new(dir), global))
                .collect()
        })
        .into_iter()
        .flatten()
        .collect();
    known.sort_by(|a, b| b.briefs.cmp(&a.briefs));
    if known.is_empty() {
        return head;
    }
    let rates = &known[0];
    let others = &known[1..];
    let tokens = briefs as f64 * rates.arm_tokens + judges as f64 * rates.judge_tokens;
    let minutes = briefs as f64 * rates.arm_minutes + judges as f64 * rates.judge_minutes;
    let cost = format!(
        "{}{} used {} tokens for the arms of {} and {} for its {}. At those rates this run is about {} tokens and {} of helper time.",
        cap(&rates.label),
        if dir.is_some() {
            ""
        } else {
            ", the largest on record,"
        },
        millions(rates.arm_total),
        plural(rates.briefs as usize, "brief"),
        millions(rates.judge_total),
        plural(rates.judges as usize, "judge run"),
        millions(tokens),
        hours(minutes)
    );
    let expected = (briefs as f64 * rates.decisive_share).round() as u64;
    let share = format!(
        "Decisive pairs in {}: {} of {}{}.",
        rates.label,
        rates.decisive,
        rates.briefs,
        if rates.flips > 0 {
            format!(", and {} flipped with the order", rates.flips)
        } else {
            String::new()
        }
    );
    let need = (expected >= MIN_DECISIVE)
        .then(|| wins_needed(expected))
        .flatten();
    let power = if expected < MIN_DECISIVE {
        format!(
            "At that rate {} give about {}, under the {MIN_DECISIVE} the word needs, so the run would end \"not shown\".",
            plural(briefs as usize, "brief"),
            plural(expected as usize, "decisive pair")
        )
    } else if let Some(need) = need {
        format!(
            "At that rate {} give about {}. \"Ahead\" then needs {need} of {expected} (p = {}), and {} of {expected} is p = {}.",
            plural(briefs as usize, "brief"),
            plural(expected as usize, "decisive pair"),
            to_fixed(sign_test(need, expected - need), 3),
            need - 1,
            to_fixed(sign_test(need - 1, expected - need + 1), 3)
        )
    } else {
        format!(
            "At that rate {} give about {}, and no result of that many passes the sign test.",
            plural(briefs as usize, "brief"),
            plural(expected as usize, "decisive pair")
        )
    };
    let beside: Vec<String> = others
        .iter()
        .filter(|other| (briefs as f64 * other.decisive_share).round() as u64 != expected)
        .map(|other| {
            format!(
                "{} had {} of {}, which would give about {}, so the count of decisive pairs varies a lot and this plan is a forecast and not a promise.",
                cap(&other.label),
                other.decisive,
                other.briefs,
                plural(
                    (briefs as f64 * other.decisive_share).round() as usize,
                    "decisive pair"
                )
            )
        })
        .collect();
    let mut parts = vec![head, cost, share, power];
    parts.extend(beside);
    parts.push(
        "`100x eval bakeoff status` says when \"ahead\" can no longer be reached, and that is the time to stop judging.".to_owned(),
    );
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_clean_wins_pass_and_five_do_not() {
        assert_eq!(wins_needed(6), Some(6));
        assert_eq!(wins_needed(5), None);
        assert_eq!(wins_needed(8), Some(8));
        assert_eq!(wins_needed(0), None);
    }

    #[test]
    fn a_plan_with_no_run_quotes_no_rates() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            plan_text(20, None, temp.path()),
            "Plan. 20 briefs mean 40 arm runs and 44 judge runs, one helper at a time."
        );
    }
}
