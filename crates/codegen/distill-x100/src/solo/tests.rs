// Modified for Distill by Samuel Fajreldines, 2026.
//! Ported vectors from upstream `test/solo.test.mjs`.

use std::fs;

use serde_json::json;

use super::*;
use crate::cli::tests::run_in;

const SEAT: &str = "a stranger on a fresh clone who owes the builder nothing";

fn items(count: usize, broken: usize, prefix: &str) -> String {
    (1..=count)
        .map(|index| {
            format!(
                "- {prefix}{index} claim {index} could be false. Proof: `npm test` printed {index} passing. Result: {}",
                if index <= broken { "broken" } else { "holds" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn challenge_built(
    suspicions: usize,
    broken: usize,
    recheck: usize,
    verdict: Option<&str>,
    seat: &str,
    recheck_seat: Option<&str>,
    fixes: bool,
) -> String {
    let verdict = verdict.unwrap_or(if broken > 0 { "fixed" } else { "holds" });
    format!(
        "# Challenge\nSeat: {seat}\n\n## Suspicions\n{}\n\n## Recheck\n{}{}\n## Fixes\n{}\nVerdict: {verdict}\n",
        items(suspicions, broken, "S"),
        recheck_seat.map_or(String::new(), |seat| format!("Seat: {seat}\n")),
        if recheck > 0 {
            items(recheck, 0, "R")
        } else {
            String::new()
        },
        if broken > 0 && fixes {
            "- S1 fixed in a1b2c3d, then `npm test` passed again\n"
        } else {
            ""
        }
    )
}

fn complete() -> String {
    challenge_built(
        5,
        0,
        3,
        None,
        SEAT,
        Some("a user on the slowest phone"),
        true,
    )
}

fn project() -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(temp.path().join(".100x")).expect("project");
    fs::create_dir_all(temp.path().join(".100x/solo")).expect("solo");
    fs::write(temp.path().join(".100x/project.md"), "# Project\n").expect("project.md");
    temp
}

fn solo_project(temp: &tempfile::TempDir) {
    fs::write(
        temp.path().join(".100x/run.json"),
        json!({ "mode": "solo" }).to_string(),
    )
    .expect("run");
}

#[test]
fn a_crlf_challenge_reads_no_headings_seats_or_items_like_upstream() {
    let text = complete().replace('\n', "\r\n");
    let read = read_challenge(&text);
    assert_eq!(read.seat, None);
    assert_eq!(read.recheck_seat, None);
    assert!(read.suspicions.is_empty());
    assert!(read.fixes.is_empty());
    assert_eq!(read.verdict.as_deref(), Some("holds"));
}

#[test]
fn an_empty_template_is_not_a_passing_complete() {
    for name in CHALLENGE_NAMES {
        let spec = challenge(name).expect("known");
        let text = challenge_template(name);
        let problems = challenge_problems(&text, spec.min, &solo_proof);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("holds 0 suspicions")),
            "{name}: {problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("no verdict yet")),
            "{name}: {problems:?}"
        );
        assert_eq!(
            read_challenge(&text).seat.as_deref(),
            Some(spec.seat),
            "{name}"
        );
    }
}

#[test]
fn a_complete_challenge_passes_and_each_missing_part_is_named() {
    assert_eq!(
        challenge_problems(&complete(), 5, &solo_proof),
        Vec::<String>::new()
    );
    let four = challenge_built(4, 0, 3, None, SEAT, Some("a user"), true);
    assert!(
        challenge_problems(&four, 5, &solo_proof)
            .iter()
            .any(|problem| problem
                .contains("holds 4 suspicions under \"## Suspicions\" and needs at least 5"))
    );
    let two = challenge_built(5, 0, 2, None, SEAT, Some("a user"), true);
    assert!(challenge_problems(&two, 5, &solo_proof)
        .iter()
        .any(|problem| problem.contains("\"## Recheck\" needs at least 3 list items and has 2")));
    let same = challenge_built(5, 0, 3, None, SEAT, Some(SEAT), true);
    assert!(
        challenge_problems(&same, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("same seat in \"## Recheck\""))
    );
    let no_recheck_seat = challenge_built(5, 0, 3, None, SEAT, None, true);
    assert!(
        challenge_problems(&no_recheck_seat, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("no \"Seat:\" line under \"## Recheck\""))
    );
    let no_seat = challenge_built(5, 0, 3, None, "<who>", Some("a user"), true);
    assert!(
        challenge_problems(&no_seat, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("no \"Seat:\" line before the first heading"))
    );
    let open = challenge_built(5, 0, 3, Some("open"), SEAT, Some("a user"), true);
    assert!(
        challenge_problems(&open, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("no verdict yet"))
    );
}

#[test]
fn a_suspicion_without_proof_or_result_does_not_count() {
    let weak = complete()
        .replace(
            "Proof: `npm test` printed 1 passing",
            "Proof: it looks fine to me",
        )
        .replacen("Result: holds", "Result: probably", 1);
    let problems = challenge_problems(&weak, 5, &solo_proof);
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("suspicion 1") && problem.contains("has no proof"))
    );
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("suspicion 1") && problem.contains("says no result"))
    );
}

#[test]
fn a_broken_suspicion_has_to_be_fixed_and_run_again() {
    let fixed = challenge_built(5, 1, 0, None, SEAT, None, true);
    assert_eq!(
        challenge_problems(&fixed, 5, &solo_proof),
        Vec::<String>::new()
    );
    let holds = challenge_built(5, 2, 0, Some("holds"), SEAT, None, true);
    assert!(
        challenge_problems(&holds, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("2 broken suspicions and the verdict holds"))
    );
    let no_fix = challenge_built(5, 1, 0, None, SEAT, None, false);
    assert!(
        challenge_problems(&no_fix, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("no list item under \"## Fixes\""))
    );
    let says_fixed = challenge_built(5, 0, 3, Some("fixed"), SEAT, Some("a user"), true);
    assert!(
        challenge_problems(&says_fixed, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("says fixed, and no suspicion is broken"))
    );
    let vague = challenge_built(5, 1, 0, None, SEAT, None, true).replace(
        "- S1 fixed in a1b2c3d, then `npm test` passed again",
        "- made it better",
    );
    assert!(
        challenge_problems(&vague, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("names no commit, path or command"))
    );
}

#[test]
fn a_recheck_that_finds_a_break_counts() {
    let text = challenge_built(5, 0, 3, Some("holds"), SEAT, Some("a user"), true).replace(
        "R2 claim 2 could be false. Proof: `npm test` printed 2 passing. Result: holds",
        "R2 claim 2 could be false. Proof: `npm test` printed 2 failing. Result: broken",
    );
    assert!(
        challenge_problems(&text, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("1 broken suspicion and the verdict holds"))
    );
}

#[test]
fn ids_are_needed_and_not_reused_and_a_fix_names_its_suspicion() {
    let body = |extra: String| {
        format!(
            "# Challenge\nSeat: {SEAT}\n\n## Suspicions\n{extra}\n\n## Recheck\nSeat: a user on the slowest phone\n{}\n\n## Fixes\n",
            items(3, 0, "R")
        )
    };
    let no_id = body(items(5, 0, "S").replacen("- S1 ", "- ", 1));
    assert!(
        challenge_problems(&no_id, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("has no id. Start it with S1"))
    );
    let twice = body(items(5, 0, "S").replacen("- S2 ", "- S1 ", 1));
    assert!(
        challenge_problems(&twice, 5, &solo_proof)
            .iter()
            .any(|problem| problem.contains("reuses the id S1"))
    );
    let two = format!(
        "# Challenge\nSeat: {SEAT}\n\n## Suspicions\n{}\n\n## Fixes\n- S1 fixed in a1b2c3d, then `npm test` passed again\n\nVerdict: fixed\n",
        items(5, 2, "S")
    );
    assert_eq!(
        challenge_problems(&two, 5, &solo_proof),
        vec![
            "S2 came out broken and no fix starts with it. Start its item under \"## Fixes\" with S2"
        ]
    );
    let both = two.replace(
        "- S1 fixed in a1b2c3d, then `npm test` passed again",
        "- S1 fixed in a1b2c3d, then `npm test` passed again\n- S2 fixed in 9f8e7d6, then `npm test` passed again",
    );
    assert_eq!(
        challenge_problems(&both, 5, &solo_proof),
        Vec::<String>::new()
    );
    let recheck_break = format!(
        "# Challenge\nSeat: {SEAT}\n\n## Suspicions\n{}\n\n## Recheck\nSeat: a user on the slowest phone\n{}\n\n## Fixes\n- fixed it in a1b2c3d, then `npm test` passed\n\nVerdict: fixed\n",
        items(5, 0, "S"),
        items(3, 1, "R")
    );
    assert_eq!(
        challenge_problems(&recheck_break, 5, &solo_proof),
        vec![
            "R1 came out broken and no fix starts with it. Start its item under \"## Fixes\" with R1"
        ]
    );
}

#[test]
fn recheck_items_and_bold_seats_follow_the_same_rules() {
    let body = |recheck: &str, fixes: &str, verdict: &str| {
        format!(
            "# Challenge\n**Seat:** {SEAT}\n\n## Suspicions\n{}\n\n## Recheck\nSeat: a user on the slowest phone\n{recheck}\n\n## Fixes\n{fixes}\n\n**Verdict: {verdict}**\n",
            items(5, 1, "S")
        )
    };
    let fix = "- S1 fixed in a1b2c3d, then `npm test` passed again";
    assert_eq!(
        challenge_problems(&body(&items(3, 0, "R"), fix, "fixed"), 5, &solo_proof),
        Vec::<String>::new()
    );
    let junk = challenge_problems(
        &body(
            "- an item with no id, no proof and no result\n- S1 reused a suspicion id. Proof: `npm test` printed it. Result: holds",
            fix,
            "fixed",
        ),
        5,
        &solo_proof,
    );
    assert!(
        junk.iter()
            .any(|problem| problem.contains("recheck item 1") && problem.contains("has no id"))
    );
    assert!(
        junk.iter()
            .any(|problem| problem.contains("recheck item 1") && problem.contains("has no proof"))
    );
    assert_eq!(
        challenge_problems(
            &body(
                &items(3, 0, "R"),
                "- Fixed the tap bug (S1) in a1b2c3d, then `npm test` passed",
                "fixed"
            ),
            5,
            &solo_proof
        ),
        vec![
            "S1 came out broken and no fix starts with it. Start its item under \"## Fixes\" with S1"
        ]
    );
}

#[test]
fn a_proof_is_a_command_a_file_or_a_commit_but_not_a_bare_number() {
    for proof in [
        "1",
        "12",
        "1234567",
        "it looked fine",
        "42 passing",
        "and/or it worked",
        "e.g. it worked",
        "a/b testing showed it",
        "`ok`",
        "`éa`",
    ] {
        assert!(!solo_proof(proof), "{proof}");
    }
    for proof in [
        "`npm test` printed 12 passing",
        "shots/review/phone-320.png",
        "a1b2c3d",
        "src/app.js line 4",
        "README.md",
        "`ls -la`",
        "`make`",
        "`42` then ran npm test`",
        ".100x/review/findings.md",
    ] {
        assert!(solo_proof(proof), "{proof}");
    }
}

#[test]
fn findings_under_suspicions_end_the_list_and_loops_count_severity_lines() {
    assert_eq!(
        loop_finding_count(
            "## F1 [major] clipped\n- F2 [minor] dim\n- [nit] odd\nmajor: x\n1. blocker y\nS1 major flaw. Proof: `a b`. Result: holds"
        ),
        5
    );
    let text = format!(
        "Judged by: looking\nSeat: a stranger\n\n## Suspicions\n{}\n- F1 [major] the button is clipped (S1)\n- minor: dim hint\n\n## Findings\n- nit: spacing\n",
        items(5, 1, "S")
    );
    assert_eq!(read_challenge(&text).suspicions.len(), 5);
}

#[test]
fn rounds_need_a_seat_and_a_recheck_when_clean_loops_need_a_seat_too() {
    let good = format!(
        "# Findings\nSeat: a staff engineer\n\n## Suspicions\n{}\n",
        items(8, 0, "S")
    );
    assert!(round_problems(&good, 2).is_empty());
    let no_seat = good.replace("Seat: a staff engineer\n", "");
    assert!(
        round_problems(&no_seat, 0)
            .iter()
            .any(|problem| problem.contains("has no \"Seat:\" line"))
    );
    assert!(
        round_problems(&no_seat, 0)
            .iter()
            .any(|problem| problem.contains("has no findings and no \"Rechecked:\" line"))
    );
    let looked = format!("{no_seat}\nRechecked: a user found no clipped button at 320px\n");
    assert!(
        round_problems(&looked, 0)
            .iter()
            .all(|problem| !problem.contains("Rechecked"))
    );
    assert!(
        loop_problems("Judged by: looking\n", 0)
            .iter()
            .any(|problem| problem.contains("has no \"Seat:\" line"))
    );
    assert!(
        loop_problems("Seat: a stranger\n", 0)
            .iter()
            .any(|problem| problem.contains("has no findings and no \"Rechecked:\" line"))
    );
}

#[test]
fn seats_change_with_the_round_and_the_loop() {
    assert_ne!(seat_for("code", 0), seat_for("code", 1));
    assert_ne!(seat_for("product", 0), seat_for("product", 1));
    assert!(brief_seat("code", 0).starts_with("Your seat this round: "));
    assert_eq!(
        loop_steps(&LoopSteps {
            name: "pass-2",
            ask: ".100x/loops/pass-2/ask.md",
            findings: ".100x/loops/pass-2/judge.md",
            answers: ".100x/loops/pass-2/answers.md",
            minutes: 20,
        })
        .len(),
        11
    );
}

#[test]
fn a_normal_run_is_not_solo_and_the_guard_ignores_a_damaged_file() {
    let temp = project();
    assert!(!is_solo(temp.path()));
    fs::write(
        temp.path().join(".100x/run.json"),
        json!({"mode":"solo"}).to_string(),
    )
    .expect("run");
    assert!(is_solo(temp.path()));
    fs::write(temp.path().join(".100x/run.json"), "{bad json").expect("run");
    assert!(!is_solo(temp.path()));
    assert!(refuse_mode_change(temp.path(), "mode.foo", Some("bar")).is_ok());
    fs::write(
        temp.path().join(".100x/run.json"),
        json!({"mode":"solo"}).to_string(),
    )
    .expect("run");
    assert!(refuse_mode_change(temp.path(), "mode", Some("solo")).is_ok());
    assert!(refuse_mode_change(temp.path(), "mode.foo", Some("bar")).is_err());
    assert!(refuse_mode_change(temp.path(), "mode", Some("mockup")).is_err());
}

#[test]
fn the_command_reports_each_owed_challenge_and_passes_when_written() {
    let temp = project();
    solo_project(&temp);
    let (code, out, err) = run_in(temp.path(), temp.path(), &["solo"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        out.contains("plan        NOT YET  .100x/solo/plan.md\n            is missing. Stage 0"),
        "{out}"
    );
    assert!(out.contains("build       NOT YET"), "{out}");
    assert!(out.contains("core        not owed yet. Stage 1"), "{out}");
    for name in ["plan", "build"] {
        fs::write(
            temp.path().join(format!(".100x/solo/{name}.md")),
            complete(),
        )
        .expect("file");
    }
    let (code, out, err) = run_in(temp.path(), temp.path(), &["solo", "check", "--json"]);
    assert_eq!(code, 0, "{err}{out}");
    let json: Value = serde_json::from_str(&out).expect("json");
    assert!(
        json["challenges"]
            .as_array()
            .expect("challenges")
            .iter()
            .all(|entry| entry["ok"] == true)
    );
    assert_eq!(json["notOwed"], json!(["core", "depth", "properties"]));
}

#[test]
fn four_suspicions_are_too_few_for_a_complete() {
    let temp = project();
    solo_project(&temp);
    fs::write(
        temp.path().join(".100x/solo/plan.md"),
        challenge_built(4, 0, 3, None, SEAT, Some("a user"), true),
    )
    .expect("plan");
    fs::write(temp.path().join(".100x/solo/build.md"), complete()).expect("build");
    let (code, out, _) = run_in(temp.path(), temp.path(), &["solo", "check"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("holds 4 suspicions under \"## Suspicions\" and needs at least 5"),
        "{out}"
    );
}

#[test]
fn new_writes_once_and_refuses_unknown_names_and_round_names() {
    let temp = project();
    solo_project(&temp);
    let (code, out, err) = run_in(temp.path(), temp.path(), &["solo", "new", "build"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Wrote .100x/solo/build.md. Stage 2"), "{out}");
    assert!(out.contains(QUESTION), "{out}");
    let text = fs::read_to_string(temp.path().join(".100x/solo/build.md")).expect("build");
    assert_eq!(text, challenge_template("build"));
    let (code, _, err) = run_in(temp.path(), temp.path(), &["solo", "new", "build"]);
    assert_eq!(code, 1);
    assert!(err.contains("already exists."), "{err}");
    assert!(err.contains("Nothing was overwritten"), "{err}");
    let (_, _, err) = run_in(temp.path(), temp.path(), &["solo", "new", "dessert"]);
    assert!(
        err.contains("takes plan, core, build, depth, properties. Got \"dessert\""),
        "{err}"
    );
    let (_, _, err) = run_in(temp.path(), temp.path(), &["solo", "new", "round-1"]);
    assert!(err.contains("Got \"round-1\""), "{err}");
}

#[test]
fn the_command_refuses_a_run_that_is_not_solo() {
    let temp = project();
    fs::write(
        temp.path().join(".100x/run.json"),
        json!({"mode":"mockup"}).to_string(),
    )
    .expect("run");
    let (code, _, err) = run_in(temp.path(), temp.path(), &["solo"]);
    assert_eq!(code, 1);
    assert!(err.contains("This is not a solo run."), "{err}");
}

fn findings_text() -> String {
    format!(
        "# Findings\nSeat: a staff engineer who is paged when this breaks and did not write it\n\n## Suspicions\n{}\n\n## F1 [major] The button is clipped\nWhere: 320px\nEvidence: shots/a.png\nFix: wrap\n\n## F2 [minor] Dim hint\n",
        items(8, 0, "S")
    )
}

fn loop_text() -> String {
    format!(
        "Judged by: looking at the screenshots\nSeat: a stranger on a phone who did not build this\n\n## Suspicions\n{}\n\nRechecked: a user on the slowest phone found no clipped button at 320px\nDrifting: no\nBetter: yes\n",
        items(5, 0, "S")
    )
}

#[test]
fn solo_problems_hold_challenges_rounds_loops_and_started_helpers() {
    let temp = project();
    solo_project(&temp);
    for name in ["plan", "build"] {
        fs::write(
            temp.path().join(format!(".100x/solo/{name}.md")),
            complete(),
        )
        .expect("challenge");
    }
    fs::create_dir_all(temp.path().join(".100x/review")).expect("review");
    fs::write(
        temp.path().join(".100x/review/findings.md"),
        findings_text(),
    )
    .expect("findings");
    fs::create_dir_all(temp.path().join(".100x/loops/pass-1")).expect("loop");
    fs::write(temp.path().join(".100x/loops/pass-1/judge.md"), loop_text()).expect("judge");
    let run = json!({"mode":"solo"});
    assert_eq!(solo_problems(temp.path(), &run), Vec::<String>::new());
    fs::write(
        temp.path().join(".100x/helpers.jsonl"),
        format!(
            "{}\n",
            json!({"at": Utc::now().to_rfc3339(), "model": "muse", "status": "finished"})
        ),
    )
    .expect("helpers");
    let problems = solo_problems(temp.path(), &run);
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("holds 1 helper run")),
        "{problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("A solo run starts no other model")),
        "{problems:?}"
    );
}

#[test]
fn an_invalid_byte_does_not_hide_valid_helper_rows() {
    let temp = project();
    let mut bytes = json!({
        "at": "2026-01-01T00:00:00.000Z",
        "model": "muse",
        "status": "finished"
    })
    .to_string()
    .into_bytes();
    bytes.extend_from_slice(b"\n\xff\n");
    fs::write(temp.path().join(".100x/helpers.jsonl"), bytes).expect("helpers");
    assert_eq!(helper_runs_since(temp.path(), Some(0)), 1);
}

#[test]
fn one_bad_byte_does_not_hide_the_open_round_or_a_loop_judge() {
    let temp = project();
    solo_project(&temp);
    fs::create_dir_all(temp.path().join(".100x/review")).expect("review");
    let round = findings_text().replacen(
        "Seat: a staff engineer who is paged when this breaks and did not write it\n",
        "",
        1,
    );
    let mut bytes = round.into_bytes();
    bytes.push(0xff);
    fs::write(temp.path().join(".100x/review/findings.md"), bytes).expect("findings");
    fs::create_dir_all(temp.path().join(".100x/loops/pass-1")).expect("loop");
    let judge = loop_text().replace(
        "Rechecked: a user on the slowest phone found no clipped button at 320px\n",
        "",
    );
    let mut bytes = judge.into_bytes();
    bytes.push(0xff);
    fs::write(temp.path().join(".100x/loops/pass-1/judge.md"), bytes).expect("judge");
    let problems = solo_problems(temp.path(), &json!({"mode":"solo"}));
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("the open round, findings.md has no \"Seat:\" line")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|problem| problem
            .starts_with("solo. loop pass-1, judge.md has no findings and no \"Rechecked:\"")),
        "{problems:?}"
    );
}

#[test]
fn a_solo_round_that_lost_a_broken_suspicion_fails() {
    let temp = project();
    solo_project(&temp);
    for name in ["plan", "build"] {
        fs::write(
            temp.path().join(format!(".100x/solo/{name}.md")),
            complete(),
        )
        .expect("challenge");
    }
    fs::create_dir_all(temp.path().join(".100x/review")).expect("review");
    let lost = findings_text()
        .replacen("Result: holds", "Result: broken", 1)
        .replacen("## F1 [major] The button is clipped", "## Note", 1)
        .replacen("## F2 [minor] Dim hint", "## Other", 1);
    fs::write(temp.path().join(".100x/review/findings.md"), lost).expect("findings");
    let problems = solo_problems(temp.path(), &json!({"mode":"solo"}));
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("1 broken suspicion and 0 findings")),
        "{problems:?}"
    );
}

#[test]
fn a_judge_run_file_and_a_late_clock_are_refused() {
    let temp = project();
    solo_project(&temp);
    for name in ["plan", "build"] {
        fs::write(
            temp.path().join(format!(".100x/solo/{name}.md")),
            complete(),
        )
        .expect("challenge");
    }
    fs::create_dir_all(temp.path().join(".100x/review")).expect("review");
    fs::write(temp.path().join(".100x/review/run.json"), "{\"pid\":1}\n").expect("run");
    let problems = solo_problems(temp.path(), &json!({"mode":"solo"}));
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("a judge command was started"))
    );
    fs::remove_file(temp.path().join(".100x/review/run.json")).expect("remove");
    let old = Utc::now() - chrono::Duration::hours(3);
    fs::write(
        temp.path().join(".100x/decisions.tsv"),
        format!("ts\tphase\tdecision\twhy\tevidence\tresult\n{}\tframe\tthe plan\tthe brief\tproject.md\tok\n", old.to_rfc3339()),
    )
    .expect("decisions");
    fs::write(
        temp.path().join(".100x/clock.json"),
        json!({"setAt": Utc::now().to_rfc3339(), "deadline": (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339()}).to_string(),
    )
    .expect("clock");
    let late = late_clock(temp.path()).expect("late clock");
    assert!(
        late.contains("cannot say there was no room for a round"),
        "{late}"
    );
}

#[test]
fn a_clip_counts_utf16_units_like_javascript() {
    let text = format!("{}{}{}", "a".repeat(57), "😀😀", "b");
    assert_eq!(clip(&text), format!("{}😀…", "a".repeat(57)));
    let short = "😀".repeat(30);
    assert_eq!(clip(&short), short);
}
