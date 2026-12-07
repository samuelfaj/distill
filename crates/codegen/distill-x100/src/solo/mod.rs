// Modified for Distill by Samuel Fajreldines, 2026.
//! The challenge files of a solo run (upstream `lib/solo.mjs`, `lib/solo-check.mjs`,
//! `100x solo`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::{CmdResult, Ctx, Fail, args, paths, project, verify};

pub const USAGE: &str = "
100x solo [check] [--json]
100x solo new <plan|core|build|depth|properties>

Helps a solo run (run.json says mode solo, set with `100x run set mode solo`): the whole pipeline done by one model, which attacks its own work in
writing at each stage, because no second model looks. The commands never start a model.
check  Says which challenge files the run owes, and what is wrong with each one. It is the same check `100x finish` makes. Exit code 1 when any is wrong or missing.
new    Writes .100x/solo/<name>.md: the seat to sit in, what to read, the questions to start from, and the form of a suspicion. It refuses to overwrite a file.
The challenges: plan (Stage 0, after the prompt check, before any code); core (Stage 1, after the Core score, before the verdict stands); build (Stage 2, when the asks are closed, before polish); depth (Stage 3, after the predicted features are built, before polish); properties (Stage 5, once the ledger has rows, before the first review round).
The procedure and the rules of a challenge are in `100x ref solo`.
";

pub const CHALLENGE_NAMES: [&str; 5] = ["plan", "core", "build", "depth", "properties"];
pub const RECHECK_MIN: usize = 3;
pub const ROUND_SUSPICIONS: usize = 8;
pub const LOOP_SUSPICIONS: usize = 5;
pub const QUESTION: &str =
    "Let's analyze this. Is it correct? Is it good? Be brutal. Assume it is not, and find out why.";

pub struct ChallengeSpec {
    pub min: usize,
    pub stage: &'static str,
    pub seat: &'static str,
    pub read: &'static str,
    pub questions: &'static [&'static str],
}

pub static CHALLENGES: [ChallengeSpec; 5] = [
    ChallengeSpec {
        min: 5,
        stage: "Stage 0, after the prompt check, before any code",
        seat: "the owner reading project.md cold on day two, who wanted something else",
        read: "project.md and the brief, word for word. Not your reasons for the plan",
        questions: &[
            "Does every ask trace to words in the brief, and is there a word in the brief that no ask covers?",
            "Which ask would I close on weak evidence, and what would strong evidence be?",
            "Which line under Properties or Rules is a claim that can be false? Write the case that would break it.",
            "What is the riskiest assumption, really? Does the Core slice test it, or something easier?",
            "What did I assume instead of asking, and which assumption is expensive to undo?",
            "What would make the owner drop this on day two? What is the best alternative, and why would anyone pick this?",
        ],
    },
    ChallengeSpec {
        min: 5,
        stage: "Stage 1, after the Core score, before the verdict stands",
        seat: "the owner opening the slice cold, with one minute",
        read: "the running slice and its screenshots. Not the core log row or your notes",
        questions: &[
            "Did the slice test the riskiest assumption, or an easier one?",
            "Score it again with the tests in `100x ref core`, from the screenshots alone. What did you see for each, and would a stranger score higher or lower?",
            "Would I send this screenshot to a friend, or am I flattered by how hard it was to make?",
            "Pivot or go on: what evidence says go on, and what would a pivot look like?",
            "What is the weakest second of the moment, and what makes it feel cheap?",
            "Does it start from the project's own command on a fresh clone?",
        ],
    },
    ChallengeSpec {
        min: 5,
        stage: "Stage 2, when the asks are closed, before polish",
        seat: "a stranger on a fresh clone who owes the builder nothing",
        read: "the running product, the README and the Asks list. Not STATE.md and not your commit messages",
        questions: &[
            "From a fresh clone, do the install and run commands work exactly as written?",
            "Which ask did I close on evidence I did not run again just now? Run it again.",
            "What breaks with empty, huge, hostile, double submitted or offline input?",
            "What did I leave as a stub, a TODO or a hard coded value that a user will hit?",
            "What does the first screen show with no data, with one item and with a thousand?",
            "Where does an error reach the user, and what does it say? What is the first line in the console?",
        ],
    },
    ChallengeSpec {
        min: 5,
        stage: "Stage 3, after the predicted features are built, before polish",
        seat: "the owner who asked for none of the extra features and will notice every one",
        read: "run.json features, their cut hints and the predicted follow ups in project.md",
        questions: &[
            "Does each feature cut cleanly? Run the cut for each one, then run the moment.",
            "Is each one a prediction of what the owner will ask for, or something I wanted to build?",
            "Does any feature make the moment worse, slower or busier?",
            "Did any feature leak into the core flow, the data or the first screen?",
            "Which feature would the owner delete first?",
        ],
    },
    ChallengeSpec {
        min: 5,
        stage: "Stage 5, once the ledger has rows, before the first review round",
        seat: "an adversary who holds the specification and is paid for every counterexample",
        read: "verify/ledger.tsv, the code each row covers and `100x ref properties`. Not the comments in the models",
        questions: &[
            "For each row, write an input or a sequence of steps that breaks the sentence, and run it against the real code.",
            "What five things must always be true about this logic that no row states? Think of conservation, order, doing it twice, bounds and who may do it.",
            "What does each model leave out? Widen one bound or add the missing case, and run it again.",
            "Which rows hold only at the smallest size? Say so in the level, and say what is not covered.",
            "Did each red run fail for the seeded defect, and not for a typo?",
            "Which covered code changed since its row last ran?",
        ],
    },
];

pub fn challenge(name: &str) -> Option<&'static ChallengeSpec> {
    CHALLENGE_NAMES
        .iter()
        .position(|known| *known == name)
        .map(|index| &CHALLENGES[index])
}

pub static SEATS_CODE: [&str; 2] = [
    "a staff engineer who is paged when this breaks and did not write it",
    "a tester paid for every bug, who starts with the inputs nobody expected",
];
pub static SEATS_PRODUCT: [&str; 2] = [
    "a stranger on a phone with ten seconds to spare, who owes the maker nothing",
    "a first time user on the slowest phone, who cannot ask anyone and will not read a manual",
];
pub static SEATS_SHIP: [&str; 2] = [
    "a person deciding whether to put their name on this, who knows the best alternative",
    "a competitor reading it to find the reason not to pick it",
];

pub static LOOP_SEATS: [&str; 3] = [
    "a stranger on a phone who did not build this and owes its maker nothing",
    "a user on the slowest phone who cannot ask anyone and will not read a manual",
    "a skeptic who has used the best alternative for years and wants a reason to stay",
];

/// `nth` counts the earlier rounds of the same lens.
pub fn seat_for(lens: &str, nth: usize) -> &'static str {
    let seats: &'static [&'static str] = match lens {
        "code" => &SEATS_CODE,
        "product" => &SEATS_PRODUCT,
        "ship" => &SEATS_SHIP,
        _ => return "",
    };
    seats[nth % seats.len()]
}

pub const BRIEF_INTRO: &str = "You built this, and now you judge it. This is a solo run: no other model looks and no helper starts, so nobody catches what you miss. Its owner is about to decide whether to publish it and put their name on it, for the people it is meant for. Your question: is it correct, is it good, is it ready to ship? Be brutal. Do not soften, balance or praise to be polite. Shipping may mean a paid product, a free tool, an open-source or MIT-licensed project or a skill other people install. Never count the lack of a price, payments, a business model or a sales route against it unless the asks name one. Every flaw you miss comes back as a bug report, a bad review or a lost user. If you would not use it or recommend it to the person it is for, say that first. You know why every choice was made, and that is the bias. Judge only what the files and the running product show, never what you remember intending.";
pub const EARLIER_SOLO: &str = "You judged this in an earlier round, then answered your own findings. Do not trust those answers. Check them.";
pub const CLEAN_LOOK: &str = "A look that finds nothing is suspect. Say what you tried and what each try would have shown if the work were broken. Then look again from the seat of a different person with harder inputs, and write one line that starts with \"Rechecked:\" and says what that second look found. Only then may the file stand with no findings.";

pub fn brief_seat(lens: &str, nth: usize) -> String {
    format!(
        "Your seat this round: {}. Say it on the first line of findings.md, as \"Seat: ...\". Until the findings are written you are that person and did not build this.",
        seat_for(lens, nth)
    )
}

pub fn brief_rules(findings: &Path, dir: &Path) -> Vec<String> {
    vec![
        format!(
            "- Write {} first, complete, before you change anything. Fixes come after triage, never during the look. Screenshots go under {}. Do not commit, deploy or push while you judge.",
            findings.display(),
            dir.display()
        ),
        "- Do not read STATE.md, your earlier answers or commit messages to decide that something is fine. They are context, not proof. Run it and look.".to_owned(),
        format!(
            "- Before you run anything, write at least {ROUND_SUSPICIONS} suspicions under \"## Suspicions\" at the top of findings.md. One list item each, a sentence that could be false, in the form \"S1 <suspicion>. Proof: <the command in backticks and its output, a screenshot path you opened, a file or a commit>. Result: holds | broken\". Fill in Proof and Result as you test. Every suspicion that comes out broken is also a finding below, one finding for each, that names its id. Not a single one may stay without proof."
        ),
        "- Reject nothing in your head. A flaw you wave off without writing it down is the flaw you will ship.".to_owned(),
    ]
}

fn loop_seat(name: &str) -> &'static str {
    let digits: String = name
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let number = if digits.is_empty() {
        1
    } else {
        digits.parse::<u64>().unwrap_or(1)
    };
    LOOP_SEATS[number.saturating_sub(1) as usize % LOOP_SEATS.len()]
}

pub struct LoopSteps<'a> {
    pub name: &'a str,
    pub ask: &'a str,
    pub findings: &'a str,
    pub answers: &'a str,
    pub minutes: u64,
}

pub fn loop_steps(steps: &LoopSteps<'_>) -> Vec<String> {
    vec![
        format!(
            "Loop {}. Solo: you did this work and you judge it. Nobody else looks. {}",
            steps.name, QUESTION
        ),
        "1. Commit what you have, so the work you judge cannot change while you judge it.".to_owned(),
        format!(
            "2. Sit in this chair: {}. Do not reread STATE.md, your decision notes or your earlier answers. They are why you cannot see the flaws.",
            loop_seat(steps.name)
        ),
        format!(
            "3. Open {} for the paths of the before and after screenshots and the run command, and read nothing more of it yet. When the product has a screen, open the before and after contact sheets, then the single full-size screenshots: the smallest phone, the landscape phone and the widest desktop. Write one line per screen into {} under \"## First look\", of what a stranger sees in ten seconds. Counts are not looking. If you cannot see images, write that as the first finding with the severity blocker, and write \"Better: no\".",
            steps.ask, steps.findings
        ),
        format!(
            "4. Now read the rest of the ask: what this loop tried to do. Choose how it must be judged and say it on the first line of {}: \"Judged by: looking\" for work a user sees or feels, \"running\" for flows and behavior, \"numbers\" for math, speed and data, \"words\" for text. A loop can need two. Pick the way that is hardest on the work, not the way that is easiest for you. On the second line write \"Seat: \" and the chair from step 2.",
            steps.findings
        ),
        format!(
            "5. Write at least {LOOP_SUSPICIONS} suspicions under \"## Suspicions\", each a sentence that could be false, in the form \"S1 <suspicion>. Proof: <the command in backticks and its output, a screenshot path you opened, a file or a commit>. Result: holds | broken\". Then test them: run the product with the command in the ask, do the main flow, look at every state you reach, use your own inputs and recompute any number another way."
        ),
        "6. Under a \"## Findings\" heading below the suspicions, write the findings, short, one line each that starts with a severity word (blocker, major, minor, nit) and says what you saw, not what you remember. Every broken suspicion is a finding of its own, named by its id.".to_owned(),
        "7. End the file with exactly these two lines: \"Drifting: yes\" or \"Drifting: no\", then \"Better: yes\" or \"Better: no\". Drifting means the work is moving away from the moment or into a bad idea, even when each change looks fine.".to_owned(),
        format!("8. {CLEAN_LOOK}"),
        format!(
            "9. Only now write {}: for each finding, fixed (say where) or rejected with evidence. To reject one, first write the best case that it is right, then the command or screenshot that beats it.",
            steps.answers
        ),
        format!(
            "10. You have {} minutes. Never play sound. Start no other agent. When done, say the Judged by line, the finding counts, the Drifting and Better lines.",
            steps.minutes
        ),
    ]
}

pub fn is_solo(root: &Path) -> bool {
    project::read_run(root)
        .ok()
        .and_then(|run| run.get("mode").and_then(Value::as_str).map(str::to_owned))
        .is_some_and(|mode| mode == "solo")
}

pub fn refuse_when_solo(root: &Path, what: &str) -> Result<(), Fail> {
    if !is_solo(root) {
        return Ok(());
    }
    Err(Fail::new(format!(
        "This is a solo run (run.json says mode solo), so no other model starts: {what}. The model in this chat builds and judges, and `100x ref solo` says how it challenges its own work. Only the owner can decide that this run is not solo, by editing .100x/run.json by hand."
    )))
}

pub fn refuse_mode_change(root: &Path, key: &str, value: Option<&str>) -> Result<(), Fail> {
    let unquoted = value.map(|value| {
        let text = value.trim();
        let bytes = text.as_bytes();
        if bytes.len() >= 2
            && matches!(bytes[0], b'"' | b'\'')
            && bytes[bytes.len() - 1] == bytes[0]
        {
            text[1..text.len() - 1].to_owned()
        } else {
            text.to_owned()
        }
    });
    let is_mode = key == "mode" || key.starts_with("mode.");
    if !is_mode || !is_solo(root) || (key == "mode" && unquoted.as_deref() == Some("solo")) {
        return Ok(());
    }
    Err(Fail::new(
        "This is a solo run, and the solo flag stays for the life of the run. Taking it off is the owner's call, made by editing .100x/run.json by hand. Nothing in a solo run may start another model.",
    ))
}

pub fn challenge_template(name: &str) -> String {
    let c = challenge(name).expect("a known challenge");
    let questions: Vec<String> = c
        .questions
        .iter()
        .map(|question| format!("- {question}"))
        .collect();
    format!(
        "# Challenge: {name}
Seat: {}

{QUESTION}

Read only: {}. Do not reread STATE.md, your decision notes or your own earlier answers until you reach Fixes. They are why you cannot see the flaws.

Questions to start from. Add your own.
{}

Write the suspicions before you run anything, at least {}. One list item each, in this form, and no list item for the form itself:
S1 <a sentence that could be false>. Proof: <the command in backticks and its output, a screenshot path you opened, a file or a commit>. Result: holds | broken

## Suspicions

## Recheck
Seat: <a different person than above, for example a user on the slowest phone>
(Only when nothing broke above: at least {RECHECK_MIN} more list items from that seat, with harder inputs, in the same form but numbered R1, R2 and so on.)

## Fixes
(One list item for each broken suspicion: what changed, the commit, and what you ran again to see it hold.)

Verdict: open
(holds: nothing broke, and the recheck is done. fixed: every broken one is fixed and run again.)
",
        c.seat,
        c.read,
        questions.join("\n"),
        c.min
    )
}

static PROOF_HEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[0-9a-f]{7,40}\b").expect("hex"));
static PROOF_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:[a-z0-9_@.-]+/)+[a-z0-9_@-]+\.[a-z][a-z0-9]{1,5}\b").expect("path")
});
static PROOF_100X: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.100x/[\w@./-]+").expect("100x path"));
static PROOF_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[a-z0-9_-]{2,}\.[a-z][a-z0-9]{1,5}\b").expect("file"));

pub fn solo_proof(text: &str) -> bool {
    // Upstream tries every backtick as an opener, so an odd count still pairs the later ones.
    for (start, _) in text.match_indices('`') {
        let rest = &text[start + 1..];
        let Some(end) = rest.find('`') else {
            continue;
        };
        let said = &rest[..end];
        let letter = said.chars().any(|c| c.is_ascii_alphabetic());
        let points = said.encode_utf16().count() >= 3
            || said
                .chars()
                .any(|c| c.is_whitespace() || c == '/' || c == '.');
        if letter && points {
            return true;
        }
    }
    for hit in PROOF_HEX.find_iter(text) {
        let said = hit.as_str();
        if said.chars().any(|c| c.is_ascii_digit()) && said.chars().any(|c| c.is_ascii_alphabetic())
        {
            return true;
        }
    }
    PROOF_PATH.is_match(text) || PROOF_100X.is_match(text) || PROOF_FILE.is_match(text)
}

static LIST_ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:[-*]|\d+[.)])\s+(\S[^\r\n]*)$").expect("list item"));
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(#{1,4})\s+([^\r\n]*)$").expect("heading"));
static SEAT_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\**Seat:\**\s*([^\r\n]*)$").expect("seat"));
static FINDING_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:#{1,4}\s+)?(?:(?:[-*]|\d+[.)])\s+)?\**(?:F\d+\s+)?\[?(blocker|major|minor|nit)\b")
        .expect("finding line")
});
static VERDICT_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\**Verdict:\**\s*\**([a-z]+)").expect("verdict"));
static PROOF_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bproof:\s*").expect("proof label"));
static RESULT_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bresult:").expect("result label"));
static RESULT_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bresult:\s*\**(holds|broken)\b").expect("result"));
static ID_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\**([sr]\d+)\b").expect("id"));
static RECHECKED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^\s*\**Rechecked:\**\s*\S").expect("rechecked"));
static LOOP_SEAT_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^\s*\**Seat:\**\s*(\S.*)$").expect("loop seat"));

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub seat: Option<String>,
    pub recheck_seat: Option<String>,
    pub verdict: Option<String>,
    pub suspicions: Vec<String>,
    pub recheck: Vec<String>,
    pub fixes: Vec<String>,
}

fn section_word(heading: &str) -> Option<&'static str> {
    let text = heading.trim().to_lowercase();
    let end = text
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
        .map_or(text.len(), |(at, _)| at);
    match &text[..end] {
        "suspicions" => Some("suspicions"),
        "recheck" => Some("recheck"),
        "fixes" => Some("fixes"),
        _ => None,
    }
}

fn flush_item(out: &mut Challenge, item: &mut Option<Vec<String>>, section: Option<&str>) {
    if let (Some(lines), Some(name)) = (item.take(), section) {
        let said = lines.join(" ");
        match name {
            "suspicions" => out.suspicions.push(said),
            "recheck" => out.recheck.push(said),
            _ => out.fixes.push(said),
        }
    }
}

pub fn read_challenge(text: &str) -> Challenge {
    let mut out = Challenge::default();
    let mut section: Option<&'static str> = None;
    let mut item: Option<Vec<String>> = None;
    for line in text.split('\n') {
        if let Some(heading) = HEADING.captures(line) {
            flush_item(&mut out, &mut item, section);
            section = section_word(&heading[2]);
            continue;
        }
        if let Some(seat) = SEAT_LINE.captures(line) {
            flush_item(&mut out, &mut item, section);
            let said = seat[1].trim_end_matches('*').trim();
            if section == Some("recheck") {
                if out.recheck_seat.is_none() {
                    out.recheck_seat = Some(said.to_owned());
                }
            } else if section.is_none() && out.seat.is_none() {
                out.seat = Some(said.to_owned());
            }
            continue;
        }
        let indented = line.chars().take_while(|c| c.is_whitespace()).count() >= 2
            && line.trim_start().chars().next().is_some();
        if FINDING_LINE.is_match(line)
            && !(item.is_some() && indented)
            && (section == Some("suspicions") || section == Some("recheck"))
        {
            flush_item(&mut out, &mut item, section);
            section = None;
            continue;
        }
        if let Some(verdict) = VERDICT_LINE.captures(line) {
            flush_item(&mut out, &mut item, section);
            out.verdict = Some(verdict[1].to_lowercase());
            continue;
        }
        let Some(name) = section else {
            continue;
        };
        let _ = name;
        if let Some(listed) = LIST_ITEM.captures(line) {
            flush_item(&mut out, &mut item, section);
            item = Some(vec![listed[1].trim().to_owned()]);
        } else if !line.trim().is_empty() {
            if let Some(lines) = item.as_mut() {
                lines.push(line.trim().to_owned());
            } else {
                flush_item(&mut out, &mut item, section);
            }
        } else {
            flush_item(&mut out, &mut item, section);
        }
    }
    flush_item(&mut out, &mut item, section);
    out
}

fn proof_of(text: &str) -> String {
    let Some(label) = PROOF_LABEL.find(text) else {
        return String::new();
    };
    let rest = &text[label.end()..];
    let end = RESULT_LABEL
        .find(rest)
        .map_or(rest.len(), |hit| hit.start());
    rest[..end].trim().to_owned()
}

fn result_of(text: &str) -> Option<String> {
    RESULT_WORD.captures(text).map(|hit| hit[1].to_lowercase())
}

fn clip(text: &str) -> String {
    if text.encode_utf16().count() > 60 {
        let mut units = 0;
        let cut: String = text
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= 59
            })
            .collect();
        format!("{cut}…")
    } else {
        text.to_owned()
    }
}

fn id_of(text: &str) -> Option<String> {
    ID_WORD.captures(text).map(|hit| hit[1].to_uppercase())
}

pub fn item_problems(
    items: &[String],
    checkable: &dyn Fn(&str) -> bool,
    label: &str,
    prefix: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, text) in items.iter().enumerate() {
        let where_ = format!("{label} {} (\"{}\")", index + 1, clip(text));
        let id = id_of(text);
        match &id {
            Some(id) if id.starts_with(prefix) => {
                if !seen.insert(id.clone()) {
                    problems.push(format!("{where_} reuses the id {id}"));
                }
            }
            _ => problems.push(format!(
                "{where_} has no id. Start it with {prefix}1, {prefix}2 and so on, so a fix can name it"
            )),
        }
        if !checkable(&proof_of(text)) {
            problems.push(format!(
                "{where_} has no proof. After \"Proof:\" name a command in backticks, a file path or a commit. A bare number is not proof"
            ));
        }
        if result_of(text).is_none() {
            problems.push(format!(
                "{where_} says no result. End it with \"Result: holds\" or \"Result: broken\""
            ));
        }
    }
    problems
}

pub fn broken_count(items: &[String]) -> usize {
    items
        .iter()
        .filter(|text| result_of(text).as_deref() == Some("broken"))
        .count()
}

fn broken_ids(items: &[String]) -> Vec<String> {
    items
        .iter()
        .filter(|text| result_of(text).as_deref() == Some("broken"))
        .filter_map(|text| id_of(text))
        .collect()
}

pub fn loop_finding_count(text: &str) -> usize {
    text.split('\n')
        .filter(|line| FINDING_LINE.is_match(line))
        .count()
}

pub fn challenge_problems(text: &str, min: usize, checkable: &dyn Fn(&str) -> bool) -> Vec<String> {
    let c = read_challenge(text);
    let mut problems = Vec::new();
    let placeholder = |seat: &Option<String>| match seat {
        None => true,
        Some(seat) => seat.is_empty() || seat.starts_with('<'),
    };
    if placeholder(&c.seat) {
        problems.push(
            "has no \"Seat:\" line before the first heading. Say who you were for this look"
                .to_owned(),
        );
    }
    if c.suspicions.len() < min {
        problems.push(format!(
            "holds {} suspicions under \"## Suspicions\" and needs at least {min}",
            c.suspicions.len()
        ));
    }
    problems.extend(item_problems(&c.suspicions, checkable, "suspicion", "S"));
    let mut all = c.suspicions.clone();
    all.extend(c.recheck.iter().cloned());
    let broken = broken_count(&all);
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    match c.verdict.as_deref() {
        None | Some("open") => problems.push(
            "has no verdict yet. Close it with \"Verdict: holds\" or \"Verdict: fixed\"".to_owned(),
        ),
        Some(verdict) if verdict != "holds" && verdict != "fixed" => problems.push(format!(
            "has the verdict \"{verdict}\". It is holds or fixed"
        )),
        Some("holds") if broken > 0 => problems.push(format!(
            "has {broken} broken suspicion{} and the verdict holds. Fix them, run them again and say \"Verdict: fixed\"",
            plural(broken)
        )),
        Some("fixed") if broken == 0 => {
            problems.push("says fixed, and no suspicion is broken".to_owned());
        }
        _ => {}
    }
    if broken > 0 {
        if c.fixes.is_empty() {
            problems.push(format!(
                "has {broken} broken suspicion{} and no list item under \"## Fixes\"",
                plural(broken)
            ));
        }
        for (index, fix) in c.fixes.iter().enumerate() {
            if !checkable(fix) {
                problems.push(format!(
                    "fix {} (\"{}\") names no commit, path or command. Say what changed and what you ran again",
                    index + 1,
                    clip(fix)
                ));
            }
        }
        for id in broken_ids(&all) {
            let starts = c.fixes.iter().any(|fix| {
                Regex::new(&format!(r"(?i)^\**{id}\b"))
                    .expect("fix id")
                    .is_match(fix)
            });
            if !starts {
                problems.push(format!(
                    "{id} came out broken and no fix starts with it. Start its item under \"## Fixes\" with {id}"
                ));
            }
        }
    } else if c.suspicions.len() >= min {
        if c.recheck.len() < RECHECK_MIN {
            problems.push(format!(
                "found nothing, so it was looked at again from another seat. \"## Recheck\" needs at least {RECHECK_MIN} list items and has {}",
                c.recheck.len()
            ));
        }
        match &c.recheck_seat {
            None => problems.push(
                "has no \"Seat:\" line under \"## Recheck\". A second look from the same chair finds the same things"
                    .to_owned(),
            ),
            Some(seat) if seat.is_empty() || seat.starts_with('<') => problems.push(
                "has no \"Seat:\" line under \"## Recheck\". A second look from the same chair finds the same things"
                    .to_owned(),
            ),
            Some(recheck_seat) => {
                if let Some(seat) = &c.seat
                    && recheck_seat.to_lowercase() == seat.to_lowercase()
                {
                    problems.push(
                        "has the same seat in \"## Recheck\" as above. Look again from another one"
                            .to_owned(),
                    );
                }
            }
        }
    }
    if !c.recheck.is_empty() {
        problems.extend(item_problems(&c.recheck, checkable, "recheck item", "R"));
    }
    problems
}

pub struct SuspicionProblems {
    pub problems: Vec<String>,
    pub broken: usize,
}

pub fn suspicion_problems(
    text: &str,
    min: usize,
    checkable: &dyn Fn(&str) -> bool,
) -> SuspicionProblems {
    let items = read_challenge(text).suspicions;
    let mut problems = Vec::new();
    if items.len() < min {
        problems.push(format!(
            "holds {} suspicions under \"## Suspicions\" and needs at least {min}, written before the checks",
            items.len()
        ));
    }
    problems.extend(item_problems(&items, checkable, "suspicion", "S"));
    SuspicionProblems {
        problems,
        broken: broken_count(&items),
    }
}

pub fn round_problems(text: &str, findings: usize) -> Vec<String> {
    let c = read_challenge(text);
    let mut problems = Vec::new();
    if c.seat
        .as_deref()
        .is_none_or(|seat| seat.is_empty() || seat.starts_with('<'))
    {
        problems.push(
            "has no \"Seat:\" line before the first heading. Say who you were for this round, as the brief asks"
                .to_owned(),
        );
    }
    if findings == 0 && !RECHECKED.is_match(text) {
        problems.push(
            "has no findings and no \"Rechecked:\" line. A look that finds nothing is looked at again from another seat, and the line says what that second look found"
                .to_owned(),
        );
    }
    problems
}

pub fn loop_problems(text: &str, findings: usize) -> Vec<String> {
    let mut problems = Vec::new();
    let seat = LOOP_SEAT_LINE
        .captures(text)
        .map(|hit| hit[1].trim().to_owned());
    if seat
        .as_deref()
        .is_none_or(|seat| seat.is_empty() || seat.starts_with('<'))
    {
        problems.push(
            "has no \"Seat:\" line. Write the chair from step 2 on the line after \"Judged by:\""
                .to_owned(),
        );
    }
    if findings == 0 && !RECHECKED.is_match(text) {
        problems.push(
            "has no findings and no \"Rechecked:\" line. A look that finds nothing is looked at again from another seat, and the line says what that second look found"
                .to_owned(),
        );
    }
    problems
}

/// The stage challenge file, `.100x/solo/<name>.md`.
pub fn challenge_file(root: &Path, name: &str) -> PathBuf {
    project::state_file(root, &["solo", &format!("{name}.md")])
}

// Upstream `verifyOn`: the project and global config decide whether property rows are asked for.
fn verify_on(root: &Path) -> bool {
    crate::config::load(root, &paths::global_dir())
        .ok()
        .and_then(|loaded| {
            loaded
                .effective
                .get("verify")
                .and_then(|value| value.get("enabled"))
                .and_then(Value::as_bool)
        })
        != Some(false)
}

// Upstream `rounds.readState`: the archived rounds, or none when the file is damaged.
fn read_state_slots(root: &Path) -> Vec<String> {
    let text = fs::read_to_string(project::state_file(root, &["review", "rounds.json"]))
        .unwrap_or_default();
    let Ok(state) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    state
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("slot"))
                .filter_map(|slot| {
                    slot.as_i64()
                        .map(|number| number.to_string())
                        .or_else(|| slot.as_str().map(str::to_owned))
                })
                .collect()
        })
        .unwrap_or_default()
}

// Upstream `rounds.roundDir`.
fn round_dir(root: &Path, slot: &str) -> PathBuf {
    project::state_file(root, &["review", &format!("round-{slot}")])
}

// Upstream `review.findingsFile`.
fn findings_file(root: &Path) -> PathBuf {
    project::state_file(root, &["review", "findings.md"])
}

// Upstream `review.loopFindingsFile`.
fn loop_findings_file(root: &Path, name: &str) -> PathBuf {
    project::state_file(root, &["loops", name, "judge.md"])
}

fn read(file: &Path) -> Option<String> {
    fs::read(file)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

pub fn needed_challenges(root: &Path, run: &Value) -> Vec<&'static str> {
    let rows = project::run_rows(root);
    let skip = Regex::new(r"(?i)\bskip(?:ped|s|ping)?\b").expect("skip");
    CHALLENGE_NAMES
        .iter()
        .copied()
        .filter(|name| match *name {
            "build" => run.get("verdict").and_then(Value::as_str) != Some("dud"),
            "core" => rows.iter().any(|row| {
                row.get("phase").map(String::as_str) == Some("core")
                    && !skip.is_match(&format!(
                        "{} {}",
                        row.get("decision").map(String::as_str).unwrap_or(""),
                        row.get("result").map(String::as_str).unwrap_or("")
                    ))
            }),
            "depth" => run
                .get("features")
                .and_then(Value::as_array)
                .is_some_and(|features| !features.is_empty()),
            "properties" => verify_on(root) && !verify::read_ledger(root).is_empty(),
            _ => true,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChallengeStatus {
    pub name: &'static str,
    pub file: String,
    pub exists: bool,
    pub problems: Vec<String>,
}

pub fn challenge_status(root: &Path, run: &Value) -> Vec<ChallengeStatus> {
    needed_challenges(root, run)
        .into_iter()
        .map(|name| {
            let text = read(&challenge_file(root, name));
            let spec = challenge(name).expect("a known challenge");
            let problems = match &text {
                None => vec![format!(
                    "is missing. {}. `100x solo new {name}` writes the file to fill in",
                    spec.stage
                )],
                Some(text) => challenge_problems(text, spec.min, &solo_proof),
            };
            ChallengeStatus {
                name,
                file: format!(".100x/solo/{name}.md"),
                exists: text.is_some(),
                problems,
            }
        })
        .collect()
}

fn round_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut files: Vec<(String, PathBuf)> = read_state_slots(root)
        .into_iter()
        .map(|slot| {
            (
                format!("round {slot}"),
                round_dir(root, &slot).join("findings.md"),
            )
        })
        .filter(|(_, file)| file.exists())
        .collect();
    if let Some(open) = read(&findings_file(root)) {
        let last = files.last().and_then(|(_, file)| read(file));
        if last.as_deref() != Some(open.as_str()) {
            files.push(("the open round".to_owned(), findings_file(root)));
        }
    }
    files
}

// Upstream `rounds.findingsFile`; the open round is `review/findings.md`.

// Upstream `review.parseFindings`: the count of unique F-ids outside the other sections.
fn finding_count(text: &str) -> usize {
    static OTHER_SECTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^#{1,4}\s+(?:earlier findings|what is good|verdict)\b")
            .expect("other section")
    });
    static HEADING_ANY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(#{1,4})\s").expect("heading"));
    static FINDING_ANY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:#{1,4}\s+|\s*[-*]\s+)\**(F\d+)\b").expect("finding"));
    let mut seen = BTreeSet::new();
    let mut skip_level = 0;
    for line in text.split('\n') {
        if let Some(heading) = HEADING_ANY.captures(line) {
            let level = heading[1].len();
            if OTHER_SECTION.is_match(line) {
                skip_level = level;
            } else if level <= skip_level {
                skip_level = 0;
            }
        }
        if skip_level > 0 {
            continue;
        }
        if let Some(hit) = FINDING_ANY.captures(line) {
            seen.insert(hit[1].to_owned());
        }
    }
    seen.len()
}

// Upstream `spend.helperRunsSince`: a line whose time cannot be read counts.
fn helper_runs_since(root: &Path, since: Option<i64>) -> usize {
    let Ok(bytes) = fs::read(project::state_file(root, &["helpers.jsonl"])) else {
        return 0;
    };
    let text = String::from_utf8_lossy(&bytes);
    text.split('\n')
        .filter(|line| {
            let line = line.trim();
            if line.is_empty() {
                return false;
            }
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                return false;
            };
            if !row.is_object() {
                return false;
            }
            let at = row
                .get("at")
                .and_then(Value::as_str)
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.timestamp_millis());
            match at {
                None => true,
                Some(at) => since.is_some_and(|since| at >= since),
            }
        })
        .count()
}

// Upstream `clock.clockSpan`: when the owner set the clock, or none.
fn clock_span_set_at(root: &Path) -> Option<i64> {
    let text = fs::read_to_string(project::state_file(root, &["clock.json"])).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    let parse = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.timestamp_millis())
    };
    parse("setAt")?;
    parse("deadline")?;
    parse("setAt")
}

fn started_at_ms(root: &Path) -> Option<i64> {
    project::started_at(root)
        .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
        .map(|at| at.timestamp_millis())
}

fn iso_millis(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

pub fn solo_problems(root: &Path, run: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let since = started_at_ms(root).map(|at| at - 60_000);
    let helpers = helper_runs_since(root, since);
    if helpers > 0 {
        errors.push(format!(
            "solo. run.json says mode solo, but .100x/helpers.jsonl holds {}. A solo run starts no other model. A run that used one is not a solo run, and only the owner says whether to take the flag off, by editing .100x/run.json by hand",
            plural_word(helpers, "helper run")
        ));
    }
    if project::state_file(root, &["review", "run.json"]).exists() {
        errors.push(
            "solo. a judge command was started with `100x review-run` (.100x/review/run.json). A solo run starts no other model"
                .to_owned(),
        );
    }
    for status in challenge_status(root, run) {
        for problem in status.problems {
            errors.push(format!("solo. {} {problem}", status.file));
        }
    }
    let mut last_seat: Option<String> = None;
    for (label, file) in round_files(root) {
        let text = read(&file).unwrap_or_default();
        let SuspicionProblems { problems, broken } =
            suspicion_problems(&text, ROUND_SUSPICIONS, &solo_proof);
        for problem in problems {
            errors.push(format!("solo. {label}, findings.md {problem}"));
        }
        let found = finding_count(&text);
        for problem in round_problems(&text, found) {
            errors.push(format!("solo. {label}, findings.md {problem}"));
        }
        let seat = read_challenge(&text)
            .seat
            .map(|seat| seat.to_lowercase())
            .filter(|seat| !seat.is_empty());
        if seat.is_some() && seat == last_seat {
            errors.push(format!(
                "solo. {label}, findings.md has the same seat as the round before. Sit somewhere else, the brief names the seat"
            ));
        }
        last_seat = seat;
        if broken > found {
            errors.push(format!(
                "solo. {label}, findings.md has {} and {}. A suspicion that came out broken is a finding, with a severity",
                plural_word(broken, "broken suspicion"),
                plural_word(found, "finding")
            ));
        }
    }
    let rounds = project::run_rows(root)
        .iter()
        .filter(|row| row.get("phase").map(String::as_str) == Some("round"))
        .count();
    let mut loops = project::pass_names(root);
    loops.extend((1..=rounds).map(|index| format!("round-{index}")));
    for name in loops {
        let Some(text) = read(&loop_findings_file(root, &name)) else {
            continue;
        };
        let SuspicionProblems { problems, broken } =
            suspicion_problems(&text, LOOP_SUSPICIONS, &solo_proof);
        for problem in problems {
            errors.push(format!("solo. loop {name}, judge.md {problem}"));
        }
        let found = loop_finding_count(&text);
        for problem in loop_problems(&text, found) {
            errors.push(format!("solo. loop {name}, judge.md {problem}"));
        }
        if broken > found {
            errors.push(format!(
                "solo. loop {name}, judge.md has {} and {}. A suspicion that came out broken is a finding, a line that starts with its severity (blocker, major, minor or nit)",
                plural_word(broken, "broken suspicion"),
                plural_word(found, "finding")
            ));
        }
    }
    errors
}

fn plural_word(count: usize, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}

pub fn late_clock(root: &Path) -> Option<String> {
    let set_at = clock_span_set_at(root)?;
    let began = started_at_ms(root)?;
    if (set_at - began).abs() <= 30 * 60_000 {
        return None;
    }
    Some(format!(
        "the clock was set at {} and the run began at {}. A clock that is not the one the run began with cannot say there was no room for a round. Run stage 6 yourself: `100x brief`, `100x review-call`, and the round procedure in `100x ref solo`",
        iso_millis(set_at),
        iso_millis(began)
    ))
}

fn require_solo(root: &Path) -> Result<(), Fail> {
    project::read_run(root)?;
    if !is_solo(root) {
        return Err(Fail::new(
            "This is not a solo run. The 100x-solo skill starts one: for a new run, after `100x init` it runs `100x run set mode solo`. A run that began another way keeps its way. A normal run judges with another model.",
        ));
    }
    Ok(())
}

fn check(ctx: &mut Ctx<'_>, root: &Path, json_out: bool) -> CmdResult {
    let mut run = project::read_run(root)?;
    if run.is_null() {
        run = Value::Object(Map::new());
    }
    let status = challenge_status(root, &run);
    let owed = needed_challenges(root, &run);
    if json_out {
        let mut challenges = Vec::new();
        for entry in &status {
            challenges.push(json!({
                "name": entry.name,
                "file": entry.file,
                "exists": entry.exists,
                "problems": entry.problems,
                "ok": entry.problems.is_empty(),
            }));
        }
        let not_owed: Vec<&str> = CHALLENGE_NAMES
            .iter()
            .copied()
            .filter(|name| !owed.contains(name))
            .collect();
        let text = serde_json::to_string_pretty(&json!({
            "challenges": challenges,
            "notOwed": not_owed,
        }))
        .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else {
        for entry in &status {
            ctx.say(format!(
                "{:<11} {}  {}",
                entry.name,
                if entry.problems.is_empty() {
                    "ok"
                } else {
                    "NOT YET"
                },
                entry.file
            ));
            for problem in &entry.problems {
                ctx.say(format!("            {problem}"));
            }
        }
        for name in CHALLENGE_NAMES.iter().filter(|name| !owed.contains(name)) {
            let spec = challenge(name).expect("a known challenge");
            ctx.say(format!("{:<11} not owed yet. {}", name, spec.stage));
        }
        let passing = status
            .iter()
            .filter(|entry| entry.problems.is_empty())
            .count();
        ctx.say(format!(
            "{passing} of {} owed challenges pass. Rounds and loops are checked by `100x finish`.",
            status.len()
        ));
    }
    Ok(if status.iter().any(|entry| !entry.problems.is_empty()) {
        1
    } else {
        0
    })
}

fn write(ctx: &mut Ctx<'_>, root: &Path, name: Option<&str>) -> CmdResult {
    let name = name.unwrap_or("");
    if !CHALLENGE_NAMES.contains(&name) {
        return Err(Fail::new(format!(
            "100x solo new takes {}. Got \"{name}\".",
            CHALLENGE_NAMES.join(", ")
        )));
    }
    let spec = challenge(name).expect("a known challenge");
    let file = challenge_file(root, name);
    if file.exists() {
        return Err(Fail::new(format!(
            "{} already exists. Open it and add to it. A second look from another seat goes under \"## Recheck\". Nothing was overwritten.",
            paths::relative(root, &file)
        )));
    }
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&file, challenge_template(name))?;
    ctx.say(format!(
        "Wrote {}. {}.",
        paths::relative(root, &file),
        spec.stage
    ));
    ctx.say(format!("Seat: {}.", spec.seat));
    ctx.say(format!("Read only: {}.", spec.read));
    ctx.say(QUESTION);
    ctx.say("Write the suspicions before you run anything, then test each one and fill in its proof and result. Run `100x solo check` when done.");
    Ok(0)
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(argv, &[("json", false)], true)?;
    let root = project::require_root(&ctx.cwd, &ctx.global)?;
    require_solo(&root)?;
    let action = parsed
        .positionals
        .first()
        .map(String::as_str)
        .unwrap_or("check");
    let name = parsed.positionals.get(1).map(String::as_str);
    if parsed.positionals.len() > 2 || (action != "new" && name.is_some()) {
        return Err(Fail::new(
            "Usage: 100x solo [check] [--json] or 100x solo new <name>. Run `100x solo --help`.",
        ));
    }
    match action {
        "check" => check(ctx, &root, parsed.flag("json")),
        "new" => write(ctx, &root, name),
        other => Err(Fail::new(format!(
            "100x solo takes check or new. Got \"{other}\". Run `100x solo --help`."
        ))),
    }
}

#[cfg(test)]
mod tests;
