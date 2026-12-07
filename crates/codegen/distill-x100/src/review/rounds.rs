// Modified for Distill by Samuel Fajreldines, 2026.
//! Judge rounds: which lens comes next and when a round is closed (upstream `lib/rounds.mjs`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::{Fail, git, jsonfile, project};

pub const LENSES: [(&str, &str); 3] = [
    ("code", "the code and how it behaves"),
    ("product", "the UI and UX"),
    ("ship", "whether it is ready to ship"),
];

/// 100x-grind keeps judging past the usual rounds until a fresh judge says yes.
pub const GRIND_STALL: usize = 3;
pub const GRIND_LIMIT: usize = 15;

pub fn review_dir(root: &Path) -> PathBuf {
    project::state_file(root, &["review"])
}

pub fn brief_file(root: &Path) -> PathBuf {
    review_dir(root).join("brief.md")
}

pub fn findings_file(root: &Path) -> PathBuf {
    review_dir(root).join("findings.md")
}

pub fn triage_file(root: &Path) -> PathBuf {
    review_dir(root).join("triage.md")
}

pub fn rounds_file(root: &Path) -> PathBuf {
    review_dir(root).join("rounds.json")
}

pub fn round_dir(root: &Path, slot: i64) -> PathBuf {
    review_dir(root).join(format!("round-{slot}"))
}

pub fn lens_name(lens: &str) -> &str {
    LENSES
        .iter()
        .find(|(name, _)| *name == lens)
        .map(|(_, words)| *words)
        .unwrap_or("")
}

/// The code and how it behaves first, then the UI and UX, and the last round is the ship test.
pub fn lens_for(slot: i64, total: i64) -> &'static str {
    if slot >= total {
        return "ship";
    }
    if slot <= total / 2 { "code" } else { "product" }
}

fn read_text(file: &Path) -> String {
    fs::read(file)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks(64) {
        let mut words = [0u32; 80];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            let at = index * 4;
            *word = u32::from_be_bytes([chunk[at], chunk[at + 1], chunk[at + 2], chunk[at + 3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) =
            (state[0], state[1], state[2], state[3], state[4]);
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hash_of(text: &str) -> String {
    sha1(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct State {
    pub entries: Vec<Value>,
    pub current: Option<Value>,
}

pub fn read_state(root: &Path) -> State {
    let text = read_text(&rounds_file(root));
    let Ok(state) = serde_json::from_str::<Value>(&text) else {
        return State::default();
    };
    State {
        entries: state
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        current: state
            .get("current")
            .filter(|value| !value.is_null())
            .cloned(),
    }
}

fn write_state(root: &Path, state: &State) -> Result<(), Fail> {
    fs::create_dir_all(review_dir(root))?;
    let mut value = Map::new();
    value.insert("entries".to_owned(), Value::Array(state.entries.clone()));
    value.insert(
        "current".to_owned(),
        state.current.clone().unwrap_or(Value::Null),
    );
    jsonfile::write(&rounds_file(root), &Value::Object(value))?;
    Ok(())
}

static VERDICT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^#{1,6}[ \t]*verdict(?-u:\b).*$").expect("verdict"));
static READY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)ready to (?:ship|sell)[^0-9A-Za-z_]{0,6}(yes|no)(?-u:\b)").expect("ready")
});

/// The judge's own answer to "is it ready to ship": true, false, or `None` when the line is missing.
pub fn parse_ready(findings_text: &str) -> Option<bool> {
    let verdict = VERDICT.find_iter(findings_text).last();
    let (text, first) = match verdict {
        Some(hit) => (&findings_text[hit.start()..], true),
        None => (findings_text, false),
    };
    let hits: Vec<_> = READY.captures_iter(text).collect();
    let hit = if first { hits.first() } else { hits.last() };
    hit.map(|hit| hit[1].eq_ignore_ascii_case("yes"))
}

fn number(value: Option<&Value>) -> i64 {
    value.and_then(Value::as_i64).unwrap_or(0)
}

fn severe(entry: &Value) -> i64 {
    number(entry.get("severities").and_then(|all| all.get("blocker")))
        + number(entry.get("severities").and_then(|all| all.get("major")))
}

/// A round with no blocker and no major, and no "not ready", has nothing left for the same lens.
pub fn converged(entry: &Value) -> bool {
    let ready = entry.get("ready").unwrap_or(&Value::Null);
    severe(entry) == 0
        && ready != &Value::Bool(false)
        && (entry.get("lens").and_then(Value::as_str) != Some("ship")
            || ready == &Value::Bool(true))
}

/// The next round to hold, skipping the rest of a clean lens.
pub fn next_slot(entries: &[Value], total: i64) -> Option<i64> {
    let last = entries.last();
    let mut slot = last
        .and_then(|entry| entry.get("slot"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + 1;
    while let Some(last) = last {
        let last_lens = last.get("lens").and_then(Value::as_str).unwrap_or("");
        if slot > total || lens_for(slot, total) != last_lens || !converged(last) {
            break;
        }
        slot += 1;
    }
    (slot <= total).then_some(slot)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrindVerdict {
    pub state: String,
    pub round: Option<i64>,
    pub best: Option<i64>,
    pub serious: i64,
    pub flags: i64,
    pub since: usize,
    pub rounds: Option<usize>,
}

impl GrindVerdict {
    fn go_on() -> Self {
        Self {
            state: "go-on".to_owned(),
            round: None,
            best: None,
            serious: 0,
            flags: 0,
            since: 0,
            rounds: None,
        }
    }
}

fn worry(entry: &Value) -> (i64, i64) {
    (
        severe(entry),
        number(entry.get("counts").and_then(|counts| counts.get("flags"))),
    )
}

fn less_worry(a: (i64, i64), b: (i64, i64)) -> bool {
    a.0 < b.0 || (a.0 == b.0 && a.1 < b.1)
}

/// Green on a ship test that says yes with no blocker and no major, stalled after three ship tests with no gain, or at the limit.
pub fn grind_verdict(entries: &[Value]) -> GrindVerdict {
    let Some(last) = entries.last() else {
        return GrindVerdict::go_on();
    };
    if last.get("lens").and_then(Value::as_str) == Some("ship") && converged(last) {
        return GrindVerdict {
            state: "green".to_owned(),
            round: last.get("slot").and_then(Value::as_i64),
            ..GrindVerdict::go_on()
        };
    }
    let tests: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry.get("lens").and_then(Value::as_str) == Some("ship"))
        .collect();
    if !tests.is_empty() {
        let mut best = 0;
        for (index, entry) in tests.iter().enumerate() {
            if less_worry(worry(entry), worry(tests[best])) {
                best = index;
            }
        }
        let since = tests.len() - 1 - best;
        if since >= GRIND_STALL {
            return GrindVerdict {
                state: "stalled".to_owned(),
                best: tests[best].get("slot").and_then(Value::as_i64),
                serious: worry(tests[best]).0,
                flags: worry(tests[best]).1,
                since,
                ..GrindVerdict::go_on()
            };
        }
    }
    if entries.len() >= GRIND_LIMIT {
        return GrindVerdict {
            state: "limit".to_owned(),
            rounds: Some(entries.len()),
            ..GrindVerdict::go_on()
        };
    }
    GrindVerdict::go_on()
}

fn count(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Said after a round closes and by `brief`, so the agent never has to work out that the grind is over.
pub fn grind_words(verdict: &GrindVerdict) -> Option<String> {
    match verdict.state.as_str() {
        "green" => Some(format!(
            "Green light. The judge of round {} said ready to ship and found no blocker or major finding.",
            verdict.round.unwrap_or_default()
        )),
        "stalled" => Some(format!(
            "Stalled. {} ship tests in a row found nothing better than round {}, which had {} among {}.",
            verdict.since,
            verdict.best.unwrap_or_default(),
            count(
                verdict.serious,
                "blocker or major finding",
                "blocker or major findings"
            ),
            count(verdict.flags, "finding", "findings")
        )),
        "limit" => Some("Round limit. The last judge did not say ready to ship.".to_owned()),
        _ => None,
    }
}

/// How many rounds the judge is planned to hold right now.
pub fn planned_for(entries: &[Value], review: &Value) -> i64 {
    let rounds = number(review.get("rounds")).max(1);
    if review.get("grind").and_then(Value::as_bool) != Some(true) {
        return rounds;
    }
    if next_slot(entries, rounds).is_some() {
        return rounds;
    }
    if grind_verdict(entries).state == "go-on" {
        entries
            .last()
            .and_then(|entry| entry.get("slot"))
            .and_then(Value::as_i64)
            .unwrap_or(0)
            + 1
    } else {
        rounds
    }
}

pub fn planned_rounds(root: &Path, review: &Value) -> i64 {
    planned_for(&read_state(root).entries, review)
}

#[derive(Debug, Clone)]
pub struct RoundStatus {
    pub total: i64,
    pub entries: Vec<Value>,
    pub last: Option<Value>,
    pub in_progress: bool,
    pub next: Option<i64>,
    pub slot: Option<i64>,
    pub lens: Option<&'static str>,
    pub done: bool,
    pub findings: String,
}

pub fn round_status(root: &Path, total: i64) -> RoundStatus {
    let state = read_state(root);
    let findings = read_text(&findings_file(root));
    let last = state.entries.last().cloned();
    let closed_round = !findings.is_empty()
        && last.as_ref().is_some_and(|last| {
            last.get("findingsHash").and_then(Value::as_str) == Some(hash_of(&findings).as_str())
                || state.current.is_none()
        });
    let in_progress = !findings.is_empty() && !closed_round;
    let next = next_slot(&state.entries, total);
    let slot = if in_progress {
        state
            .current
            .as_ref()
            .and_then(|current| current.get("slot"))
            .and_then(Value::as_i64)
            .or(next)
            .or(Some(total))
    } else {
        next
    };
    RoundStatus {
        total,
        entries: state.entries,
        last,
        in_progress,
        next,
        slot,
        lens: slot.map(|slot| lens_for(slot, total)),
        done: !in_progress && next.is_none(),
        findings,
    }
}

/// The rounds whose findings were written to after they closed.
pub fn edited_after_close(root: &Path) -> Vec<i64> {
    let state = read_state(root);
    let mut edited = Vec::new();
    for (index, entry) in state.entries.iter().enumerate() {
        let Some(hash) = entry.get("findingsHash").and_then(Value::as_str) else {
            continue;
        };
        let archived = round_dir(root, entry.get("slot").and_then(Value::as_i64).unwrap_or(0))
            .join("findings.md");
        let mut copies = Vec::new();
        if archived.exists() {
            copies.push(read_text(&archived));
        }
        let open = if index == state.entries.len() - 1 && state.current.is_none() {
            read_text(&findings_file(root))
        } else {
            String::new()
        };
        if !open.is_empty() {
            copies.push(open);
        }
        if copies.iter().any(|text| hash_of(text) != hash) {
            edited.push(entry.get("slot").and_then(Value::as_i64).unwrap_or(0));
        }
    }
    edited.sort_unstable();
    edited.dedup();
    edited
}

#[derive(Debug, Clone, Default)]
pub struct TriageSummary {
    pub flags: i64,
    pub accepted: i64,
    pub rejected: i64,
    pub deferred: i64,
    pub by_severity: Value,
}

#[derive(Debug, Clone, Default)]
pub struct TriageOutcome {
    pub errors: Vec<String>,
    pub summary: Option<TriageSummary>,
}

fn iso_millis(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn modified_iso(path: &Path) -> Option<String> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(modified).to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// What closing the round now would record, without writing anything.
pub fn pending_entry(
    root: &Path,
    total: i64,
    triage: &TriageOutcome,
    now: DateTime<Utc>,
) -> Option<Value> {
    let status = round_status(root, total);
    if !status.in_progress || !triage.errors.is_empty() {
        return None;
    }
    let summary = triage.summary.as_ref()?;
    let briefed = brief_file(root)
        .exists()
        .then(|| modified_iso(&brief_file(root)))
        .flatten();
    let state = read_state(root);
    let slot = status.slot?;
    Some(json!({
        "slot": slot,
        "lens": lens_for(slot, total),
        "briefedAt": briefed,
        "briefHead": state.current.as_ref().and_then(|current| current.get("head")).cloned().unwrap_or(Value::Null),
        "closedAt": iso_millis(now),
        "findingsHash": hash_of(&status.findings),
        "ready": parse_ready(&status.findings),
        "counts": {
            "flags": summary.flags,
            "accepted": summary.accepted,
            "rejected": summary.rejected,
            "deferred": summary.deferred,
        },
        "severities": summary.by_severity,
    }))
}

/// Closes the round whose triage passes and keeps its files.
pub fn close_round(
    root: &Path,
    total: i64,
    triage: &TriageOutcome,
    now: DateTime<Utc>,
) -> Result<Option<Value>, Fail> {
    let Some(entry) = pending_entry(root, total, triage, now) else {
        return Ok(None);
    };
    let mut state = read_state(root);
    let dir = round_dir(root, entry.get("slot").and_then(Value::as_i64).unwrap_or(0));
    fs::create_dir_all(&dir)?;
    for (from, name) in [
        (brief_file(root), "brief.md"),
        (findings_file(root), "findings.md"),
        (triage_file(root), "triage.md"),
    ] {
        if from.exists() {
            fs::copy(&from, dir.join(name))?;
        }
    }
    state.entries.push(entry.clone());
    state.current = None;
    write_state(root, &state)?;
    Ok(Some(entry))
}

#[derive(Debug, Clone)]
pub struct Started {
    pub done: bool,
    pub slot: Option<i64>,
    pub lens: Option<&'static str>,
    pub fresh: bool,
    pub held: usize,
}

/// Called when the brief is written. A round still open keeps its findings; a closed one is cleared.
pub fn start_round(root: &Path, total: i64) -> Result<Started, Fail> {
    let status = round_status(root, total);
    if status.in_progress {
        let mut state = read_state(root);
        let slot = status.slot.unwrap_or(total);
        let current_slot = state
            .current
            .as_ref()
            .and_then(|current| current.get("slot"))
            .and_then(Value::as_i64);
        if current_slot != Some(slot) {
            state.current = Some(json!({
                "slot": slot,
                "lens": lens_for(slot, total),
                "total": total,
                "head": git::git(root, &["rev-parse", "HEAD"]),
            }));
            write_state(root, &state)?;
        }
        return Ok(Started {
            done: false,
            slot: Some(slot),
            lens: Some(lens_for(slot, total)),
            fresh: false,
            held: status.entries.len(),
        });
    }
    let Some(next) = status.next else {
        return Ok(Started {
            done: true,
            slot: None,
            lens: None,
            fresh: false,
            held: status.entries.len(),
        });
    };
    for file in [findings_file(root), triage_file(root)] {
        let _ = fs::remove_file(file);
    }
    let mut state = read_state(root);
    state.current = Some(json!({
        "slot": next,
        "lens": lens_for(next, total),
        "total": total,
        "head": git::git(root, &["rev-parse", "HEAD"]),
    }));
    write_state(root, &state)?;
    Ok(Started {
        done: false,
        slot: Some(next),
        lens: Some(lens_for(next, total)),
        fresh: true,
        held: status.entries.len(),
    })
}

pub fn describe_entry(entry: &Value) -> String {
    format!(
        "round {} ({})",
        entry.get("slot").and_then(Value::as_i64).unwrap_or(0),
        lens_name(entry.get("lens").and_then(Value::as_str).unwrap_or(""))
    )
}

/// The counts of every closed round, as `finish` and `report` show them.
pub fn rounds_summary(root: &Path, total: i64) -> Option<Value> {
    let entries = read_state(root).entries;
    if entries.is_empty() {
        return None;
    }
    let sum = |key: &str| -> i64 {
        entries
            .iter()
            .map(|entry| number(entry.get("counts").and_then(|counts| counts.get(key))))
            .sum()
    };
    let last_ready = entries
        .last()
        .and_then(|entry| entry.get("ready"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut severities = Map::new();
    for severity in ["blocker", "major", "minor", "nit"] {
        severities.insert(
            severity.to_owned(),
            json!(
                entries
                    .iter()
                    .map(|entry| number(entry.get("severities").and_then(|all| all.get(severity))))
                    .sum::<i64>()
            ),
        );
    }
    let planned = total.max(
        entries
            .last()
            .and_then(|entry| entry.get("slot"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
    );
    Some(json!({
        "held": entries.len(),
        "planned": planned,
        "lenses": entries.iter().map(|entry| lens_name(entry.get("lens").and_then(Value::as_str).unwrap_or(""))).collect::<Vec<_>>(),
        "lastReady": last_ready,
        "counts": {
            "flags": sum("flags"),
            "accepted": sum("accepted"),
            "rejected": sum("rejected"),
            "deferred": sum("deferred"),
        },
        "severities": Value::Object(severities),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(slot: i64, lens: &str, blocker: i64, major: i64, ready: Value) -> Value {
        json!({
            "slot": slot,
            "lens": lens,
            "ready": ready,
            "severities": {"blocker": blocker, "major": major, "minor": 1, "nit": 0},
            "counts": {"flags": 3},
        })
    }

    #[test]
    fn the_last_round_is_the_ship_test_and_the_earlier_rounds_run_code_then_product() {
        let plan = |total: i64| {
            (1..=total)
                .map(|slot| lens_for(slot, total))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(plan(1), "ship");
        assert_eq!(plan(2), "code ship");
        assert_eq!(plan(3), "code product ship");
        assert_eq!(plan(4), "code code product ship");
        assert_eq!(plan(5), "code code product product ship");
    }

    #[test]
    fn a_clean_round_skips_the_rest_of_its_lens_and_a_dirty_one_does_not() {
        assert_eq!(next_slot(&[], 5), Some(1));
        assert_eq!(
            next_slot(&[entry(1, "code", 0, 2, json!(true))], 5),
            Some(2)
        );
        assert_eq!(
            next_slot(&[entry(1, "code", 0, 0, json!(true))], 5),
            Some(3)
        );
        assert_eq!(
            next_slot(
                &[
                    entry(1, "code", 0, 0, json!(true)),
                    entry(3, "product", 0, 0, json!(true))
                ],
                5
            ),
            Some(5)
        );
        assert_eq!(
            next_slot(
                &[
                    entry(1, "code", 0, 0, json!(true)),
                    entry(3, "product", 0, 0, json!(true)),
                    entry(5, "ship", 0, 0, json!(true))
                ],
                5
            ),
            None
        );
        assert_eq!(
            next_slot(&[entry(1, "code", 0, 0, json!(false))], 5),
            Some(2)
        );
    }

    #[test]
    fn the_ready_line_is_read_from_the_verdict_section_and_a_quote_does_not_answer() {
        assert_eq!(
            parse_ready("## Verdict\nReady to ship: yes\nKeep going."),
            Some(true)
        );
        assert_eq!(
            parse_ready("## Verdict\n**Ready to ship:** no\n"),
            Some(false)
        );
        assert_eq!(
            parse_ready(
                "Ready to ship: no\n\n## F1 [minor] The page says \"ready to ship: yes\"\n"
            ),
            Some(true)
        );
        assert_eq!(
            parse_ready("## F1 [minor] Says ready to ship: yes\n\n## Verdict\nKeep going.\n"),
            None
        );
    }

    #[test]
    fn the_answer_boundary_is_ascii_like_the_upstream_regex() {
        assert_eq!(
            parse_ready("## Verdict\nReady to ship: noです\n"),
            Some(false)
        );
        assert_eq!(parse_ready("Ready to ship: はいyes\n"), Some(true));
        assert!(VERDICT.is_match("## Verdictです"));
    }

    #[test]
    fn a_round_closes_once_and_its_findings_are_archived() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(review_dir(root)).expect("review");
        fs::write(
            findings_file(root),
            "# Findings\n## F1 [minor] x\n## Verdict\nReady to ship: yes\n",
        )
        .expect("findings");
        fs::write(triage_file(root), "F1 accept. fixed in abc1234\n").expect("triage");
        let started = start_round(root, 3).expect("start");
        assert_eq!(started.slot, Some(1));
        let triage = TriageOutcome {
            errors: Vec::new(),
            summary: Some(TriageSummary {
                flags: 1,
                accepted: 1,
                by_severity: json!({"blocker": 0, "major": 0, "minor": 1, "nit": 0}),
                ..TriageSummary::default()
            }),
        };
        let now = Utc::now();
        assert!(close_round(root, 3, &triage, now).expect("close").is_some());
        assert!(round_dir(root, 1).join("findings.md").exists());
        assert_eq!(read_state(root).entries.len(), 1);
        assert!(close_round(root, 3, &triage, now).expect("again").is_none());
    }

    #[test]
    fn a_byte_that_is_not_utf8_keeps_the_round_open_instead_of_clearing_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::create_dir_all(review_dir(root)).expect("review");
        fs::write(findings_file(root), b"# Findings\n## F1 [minor] x\n\xff\n").expect("findings");
        fs::write(triage_file(root), "F1 accept. fixed in abc1234\n").expect("triage");
        let status = round_status(root, 3);
        assert!(status.in_progress);
        let started = start_round(root, 3).expect("start");
        assert!(!started.fresh);
        assert!(findings_file(root).exists());
        assert!(triage_file(root).exists());
    }

    #[test]
    fn a_ship_test_is_clean_only_when_the_judge_said_yes() {
        assert!(converged(&entry(5, "ship", 0, 0, json!(true))));
        assert!(!converged(&entry(5, "ship", 0, 0, Value::Null)));
        assert!(!converged(&entry(5, "ship", 0, 1, json!(true))));
    }

    #[test]
    fn three_ship_tests_without_gain_stall_the_grind() {
        let verdict = grind_verdict(&[
            entry(5, "ship", 0, 2, json!(false)),
            entry(6, "ship", 0, 2, json!(false)),
            entry(7, "ship", 0, 3, json!(false)),
            entry(8, "ship", 0, 2, json!(false)),
        ]);
        assert_eq!(verdict.state, "stalled");
        assert_eq!(verdict.best, Some(5));
        assert_eq!(verdict.since, 3);
        assert_eq!(grind_verdict(&[]).state, "go-on");
        assert_eq!(
            grind_verdict(&[entry(5, "ship", 0, 0, json!(true))]).state,
            "green"
        );
    }
}
