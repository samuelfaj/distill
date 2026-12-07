// Modified for Distill by Samuel Fajreldines, 2026.
use super::*;
use distill_chat_state::UsageLedger;
use distill_sampling_types::TokenUsage;

fn tu(prompt: u32, completion: u32) -> TokenUsage {
    TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        reasoning_tokens: 0,
        cached_prompt_tokens: 0,
        cache_creation_prompt_tokens: 0,
        cache_creation_1h_prompt_tokens: 0,
    }
}

fn attribution(id: &str) -> distill_chat_state::UsageAttribution {
    distill_chat_state::UsageAttribution {
        attempt_id: id.to_owned(),
        task_id: None,
        turn_id: None,
        request_id: None,
        role: "auxiliary".to_owned(),
        model_id: "m".to_owned(),
        endpoint: None,
        requested_effort: None,
        reason: None,
        bytes_in: None,
        source_kind: None,
        final_decision: None,
        bytes_out: None,
        applied_effort: None,
        status: distill_chat_state::UsageCallStatus::Failed,
        usage: None,
        usage_complete: false,
        api_duration_ms: None,
        cost_usd_ticks: None,
        cache_lifetime_secs: None,
        cost_basis: distill_chat_state::UsageCostBasis::Unknown,
    }
}

fn live(calls: &[(&str, u32, u32, Option<i64>)]) -> UsageSummary {
    let mut ledger = UsageLedger::default();
    for (model, prompt, completion, cost) in calls {
        ledger.record_main_loop_call(model, &tu(*prompt, *completion), Some(10), *cost);
    }
    UsageSummary::from_ledger(&ledger)
}

fn completed_attribution(
    id: &str,
    role: &str,
    model: &str,
    turn: Option<&str>,
    prompt: u32,
    completion: u32,
    cost: i64,
) -> distill_chat_state::UsageAttribution {
    let mut row = attribution(id);
    row.role = role.to_owned();
    row.model_id = model.to_owned();
    row.turn_id = turn.map(str::to_owned);
    row.status = distill_chat_state::UsageCallStatus::Completed;
    row.usage = Some(tu(prompt, completion));
    row.usage_complete = true;
    row.cost_usd_ticks = Some(cost);
    row.cost_basis = distill_chat_state::UsageCostBasis::Reported;
    row
}

#[test]
fn first_turn_writes_session_and_one_turn() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "2026-08-26T00:00:00Z", &first, None);

    let [t0] = file.turns.as_slice() else {
        panic!("expected one turn: {:?}", file.turns);
    };
    assert_eq!(t0.turn_number, 1);
    assert_eq!(t0.usage.input_tokens, 100);
    assert_eq!(t0.usage.output_tokens, 20);
    assert_eq!(t0.usage.cost_usd_ticks, Some(50));
    assert_eq!(file.session.input_tokens, 100);
    assert_eq!(file.session.output_tokens, 20);
    assert_eq!(file.session.turn_count, 1);
    assert_eq!(file.session.cost_usd_ticks, Some(50));
    assert_eq!(file.session.primary_model_id.as_deref(), Some("grok-4"));
    assert_eq!(file.updated_at, "2026-08-26T00:00:00Z");
}

/// Utility outcomes reach usage.json without GROK_LOG_JEV, per turn as a delta,
/// and a turn whose only news is a counter (no tokens) still writes it.
#[test]
fn utility_outcomes_persist_as_turn_deltas_without_moving_billing() {
    let mut ledger = UsageLedger::default();
    ledger.record_main_loop_call("grok-4", &tu(100, 20), Some(10), Some(50));
    ledger.record_utility_outcome("shell", "compress", 2, 10_000, 3_000);
    let first = UsageSummary::from_ledger(&ledger);
    let mut file = SessionUsageFile::new("sess-1");
    file.apply_turn(1, "t1", &first, None);

    ledger.record_utility_outcome("shell", "defer:required-dominates", 0, 6_000, 6_000);
    let second = UsageSummary::from_ledger(&ledger);
    file.apply_turn(2, "t2", &second, Some(&first));

    let [t1, t2] = file.turns.as_slice() else {
        panic!("expected two turns: {:?}", file.turns);
    };
    assert_eq!(t1.usage.utility_outcomes["shell"].decisions["compress"], 1);
    let delta = &t2.usage.utility_outcomes["shell"];
    assert_eq!(
        delta.decisions.get("compress"),
        None,
        "turn 2 carries only its own decision"
    );
    assert_eq!(delta.decisions["defer:required-dominates"], 1);
    assert_eq!((delta.bytes_in, delta.bytes_out), (6_000, 6_000));
    let session = &file.session.utility_outcomes["shell"];
    assert_eq!(session.decisions.values().sum::<u64>(), 2);
    assert_eq!(
        (session.chunks, session.bytes_in, session.bytes_out),
        (2, 16_000, 9_000)
    );
    assert_eq!(file.session.input_tokens, 100);
    assert_eq!(t2.usage.model_calls, 0);
    assert_eq!(file.session.cost_usd_ticks, Some(50));
    let json = serde_json::to_value(&file).expect("serialize usage file");
    assert_eq!(
        json["session"]["utilityOutcomes"]["shell"]["bytes_in"],
        16_000
    );
}

#[test]
fn auxiliary_missing_usage_is_visible_as_incomplete_and_non_free() {
    let mut ledger = UsageLedger::default();
    ledger.record_auxiliary_call("recap-model", None, Some(12), None, false);

    let summary = UsageSummary::from_ledger(&ledger);
    assert_eq!(summary.model_calls, 1);
    assert_eq!(summary.input_tokens, 0);
    assert_eq!(summary.output_tokens, 0);
    assert_eq!(summary.cost_usd_ticks, None);
    assert!(summary.cost_is_partial);
    assert!(summary.usage_is_incomplete);
    assert_eq!(summary.model_usage["recap-model"].model_calls, 1);
}

#[test]
fn session_primary_model_is_the_most_used_not_the_last_turn() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 80, 10, Some(40))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(
        2,
        "t2",
        &live(&[
            ("grok-4", 100, 20, Some(50)),
            ("grok-4", 80, 10, Some(40)),
            ("grok-fast", 10, 2, Some(1)),
        ]),
        Some(&first),
    );

    assert_eq!(
        file.turns
            .get(1)
            .and_then(|t| t.usage.primary_model_id.as_deref()),
        Some("grok-fast")
    );
    assert_eq!(file.session.primary_model_id.as_deref(), Some("grok-4"));
}

#[test]
fn second_turn_appends_and_session_becomes_latest_ledger() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(
        2,
        "t2",
        &live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 40, 10, Some(20))]),
        Some(&first),
    );

    let [_, t1] = file.turns.as_slice() else {
        panic!("expected two turns: {:?}", file.turns);
    };
    assert_eq!(t1.turn_number, 2);
    assert_eq!(t1.usage.input_tokens, 40);
    assert_eq!(t1.usage.output_tokens, 10);
    assert_eq!(t1.usage.cost_usd_ticks, Some(20));
    assert_eq!(file.session.input_tokens, 140);
    assert_eq!(file.session.output_tokens, 30);
    assert_eq!(file.session.turn_count, 2);
    assert_eq!(file.session.cost_usd_ticks, Some(70));
}

/// The one-hour share of cache writes (billed at 2x, against 1.25x for five-minute) is kept per
/// turn and per model in usage.json, and a file written before the split loads with every write
/// read as five-minute.
#[test]
fn one_hour_cache_writes_persist_as_turn_deltas_and_old_files_still_load() {
    let with_writes = |calls: &[(u32, u32)]| {
        let mut ledger = UsageLedger::default();
        for (written, one_hour) in calls {
            let mut call = tu(1_000, 10);
            call.cache_creation_prompt_tokens = *written;
            call.cache_creation_1h_prompt_tokens = *one_hour;
            ledger.record_main_loop_call("claude", &call, Some(10), Some(5));
        }
        UsageSummary::from_ledger(&ledger)
    };
    let mut file = SessionUsageFile::new("sess-1");
    let first = with_writes(&[(300, 200)]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(2, "t2", &with_writes(&[(300, 200), (100, 0)]), Some(&first));

    let [t0, t1] = file.turns.as_slice() else {
        panic!("expected two turns: {:?}", file.turns);
    };
    assert_eq!(t0.usage.cache_creation_1h_tokens, 200);
    assert_eq!(t1.usage.cache_creation_tokens, 100);
    assert_eq!(t1.usage.cache_creation_1h_tokens, 0);
    assert_eq!(file.session.cache_creation_1h_tokens, 200);
    assert_eq!(
        file.session.model_usage["claude"].cache_creation_1h_tokens,
        200
    );

    let old: UsageSummary = serde_json::from_value(serde_json::json!({
        "inputTokens": 10, "cacheCreationTokens": 4, "modelCalls": 1
    }))
    .expect("a file from before the split loads");
    assert_eq!(old.cache_creation_1h_tokens, 0);
}

/// The turn outcome record rides on its turn's row: set once at turn end, kept when a late fold
/// adds usage to the row, absent on rows without one, and a file written before the record
/// existed still loads.
#[test]
fn turn_outcome_rides_its_row_and_old_files_still_load() {
    let old: SessionUsageFile = serde_json::from_value(serde_json::json!({
        "sessionId": "sess-old",
        "session": {"inputTokens": 10, "modelCalls": 1},
        "turns": [{"turnNumber": 1, "endedAt": "t1", "inputTokens": 10, "modelCalls": 1}]
    }))
    .expect("a file from before the record loads");
    assert_eq!(old.turns[0].outcome, None);
    assert_eq!(old.turns[0].usage.input_tokens, 10);

    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("m", 10, 1, Some(3))]);
    file.apply_turn(1, "t1", &first, None);
    let record = distill_session_events::TurnOutcomeRecord {
        mode_choice: "ultrasave".into(),
        mode_rounds: [("ultrasave".to_owned(), 1)].into(),
        verification: "unverified".into(),
        verification_reason: Some("no_check".into()),
        ..Default::default()
    };
    assert!(file.set_turn_outcome(1, record.clone()));
    assert!(
        !file.set_turn_outcome(9, record.clone()),
        "no row, nothing attached"
    );
    let second = live(&[("m", 10, 1, Some(3)), ("m", 5, 1, Some(2))]);
    file.apply_turn(1, "t1-late", &second, Some(&first));
    assert_eq!(file.turns.len(), 1);
    assert_eq!(
        file.turns[0].outcome.as_ref(),
        Some(&record),
        "a late fold keeps the record"
    );

    let written = serde_json::to_value(&file).unwrap();
    assert_eq!(written["turns"][0]["outcome"]["mode_choice"], "ultrasave");
    let reloaded: SessionUsageFile = serde_json::from_value(written).unwrap();
    assert_eq!(reloaded.turns[0].outcome, Some(record));
    file.apply_turn(
        2,
        "t2",
        &live(&[
            ("m", 10, 1, Some(3)),
            ("m", 5, 1, Some(2)),
            ("m", 1, 1, None),
        ]),
        Some(&second),
    );
    assert!(
        serde_json::to_value(&file).unwrap()["turns"][1]
            .get("outcome")
            .is_none()
    );
}

/// Cache breaks reach usage.json per cause, per turn as a delta like the other counters, and each
/// main row carries the cache lifetime its request got, so a break can be tied to a lifetime
/// switch from the file alone. A file written before either existed still loads.
#[test]
fn cache_breaks_and_row_lifetimes_persist_and_old_files_still_load() {
    let mut ledger = UsageLedger::default();
    let mut main_row = completed_attribution("sampler:1", "main", "claude", Some("1"), 900, 10, 5);
    main_row.cache_lifetime_secs = Some(300);
    ledger.record_attribution(main_row);
    let lifetime_switch = distill_chat_state::CacheBreak {
        cache_lifetime_secs: Some(300),
        request_cache_lifetime_secs: Some(3_600),
        lifetime_changed: true,
        ..Default::default()
    };
    ledger.record_cache_break(lifetime_switch.clone());
    let first = UsageSummary::from_ledger(&ledger);
    let mut file = SessionUsageFile::new("sess-1");
    file.apply_turn(1, "t1", &first, None);
    ledger.record_cache_break(lifetime_switch);
    ledger.record_cache_break(distill_chat_state::CacheBreak {
        first_changed_index: Some(7),
        after_no_tool_round: true,
        ..Default::default()
    });
    file.apply_turn(2, "t2", &UsageSummary::from_ledger(&ledger), Some(&first));

    let [t1, t2] = file.turns.as_slice() else {
        panic!("expected two turns: {:?}", file.turns);
    };
    assert_eq!(t1.usage.cache_breaks.lifetime_changed, 1);
    assert_eq!(
        t2.usage.cache_breaks.lifetime_changed, 1,
        "turn 2 carries only its own"
    );
    assert_eq!(t2.usage.cache_breaks.prefix_changed, 1);
    assert_eq!(file.session.cache_breaks.lifetime_changed, 2);
    assert_eq!(file.session.cache_breaks.after_no_tool_round, 1);
    let json = serde_json::to_value(&file).expect("serialize usage file");
    assert_eq!(json["session"]["cacheBreaks"]["lifetimeChanged"], 2);
    assert_eq!(
        json["session"]["attributions"][0]["cache_lifetime_secs"],
        300
    );

    let old: SessionUsageFile = serde_json::from_value(serde_json::json!({
        "sessionId": "old",
        "session": {"inputTokens": 10, "modelCalls": 1, "attributions": [{
            "attempt_id": "a", "role": "main", "model_id": "m",
            "status": "completed", "cost_basis": "unknown"
        }]},
        "turns": [{"turnNumber": 1, "inputTokens": 10, "modelCalls": 1}]
    }))
    .expect("a file from before the cache-break counters loads");
    assert!(old.session.cache_breaks.is_empty());
    assert_eq!(old.session.attributions[0].cache_lifetime_secs, None);
}

#[test]
fn inherited_turn_number_without_fold_appends() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.restore_apply_cursor(None, None);
    let resumed = live(&[("grok-4", 10, 2, Some(5))]);
    file.apply_turn(1, "t-resume", &resumed, None);

    let [t0, t1] = file.turns.as_slice() else {
        panic!("expected two turns: {:?}", file.turns);
    };
    assert_eq!(t0.turn_number, 1);
    assert_eq!(t0.usage.input_tokens, 100);
    assert_eq!(t1.turn_number, 2);
    assert_eq!(t1.usage.input_tokens, 10);
    assert_eq!(file.session.input_tokens, 110);
    assert_eq!(file.session.turn_count, 2);
}

#[test]
fn duplicate_turn_number_zero_delta_does_not_mutate_turns() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(1, "t1-again", &first, Some(&first));

    let [t0] = file.turns.as_slice() else {
        panic!("expected one turn: {:?}", file.turns);
    };
    assert_eq!(t0.ended_at, "t1");
    assert_eq!(file.session.turn_count, 1);
    assert_eq!(file.updated_at, "t1-again");
}

#[test]
fn newer_known_turn_does_not_clear_legacy_unknown_incompleteness() {
    let mut file: SessionUsageFile = serde_json::from_value(serde_json::json!({
        "sessionId": "sess-1",
        "session": {
            "modelCalls": 1,
            "usageIsIncomplete": true
        },
        "turns": [{
            "turnNumber": 1,
            "modelCalls": 1,
            "usageIsIncomplete": true
        }]
    }))
    .unwrap();

    let known = live(&[("grok-4", 10, 2, Some(5))]);
    file.apply_turn(2, "t2", &known, None);

    assert!(file.turn(1).unwrap().usage.usage_is_incomplete);
    assert!(file.session.usage_is_incomplete);
    assert!(file.session.pending_attempt_ids.is_empty());

    let mut session_only: SessionUsageFile = serde_json::from_value(serde_json::json!({
        "sessionId": "sess-1",
        "session": {
            "modelCalls": 0,
            "usageIsIncomplete": true
        },
        "turns": []
    }))
    .unwrap();
    session_only.apply_turn(1, "new", &known, None);
    assert!(session_only.session.usage_is_incomplete);

    let mut pending_ledger = UsageLedger::default();
    pending_ledger.record_main_loop_call("grok-4", &tu(10, 2), Some(10), Some(5));
    pending_ledger.register_pending_attempt("initial-title:legacy".to_owned());
    let pending = UsageSummary::from_ledger(&pending_ledger);
    session_only.apply_turn(2, "pending", &pending, None);
    assert!(session_only.session.usage_is_incomplete);
    assert_eq!(
        session_only.session.pending_attempt_ids,
        vec!["initial-title:legacy"]
    );

    let mut title = attribution("initial-title:legacy");
    title.status = distill_chat_state::UsageCallStatus::Completed;
    title.usage = Some(tu(4, 2));
    title.usage_complete = true;
    title.cost_usd_ticks = Some(7);
    title.cost_basis = distill_chat_state::UsageCostBasis::Reported;
    pending_ledger.record_attribution(title);
    let terminal = UsageSummary::from_ledger(&pending_ledger);
    session_only.apply_turn(2, "terminal", &terminal, Some(&pending));
    assert!(session_only.session.usage_is_incomplete);
    assert!(session_only.session.permanent_incomplete);
    assert!(session_only.session.pending_attempt_ids.is_empty());
}

#[test]
fn duplicate_turn_number_folds_extra_live_usage() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    let continued = live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 40, 10, Some(20))]);
    file.apply_turn(1, "t1-late", &continued, Some(&first));

    let [t0] = file.turns.as_slice() else {
        panic!("expected one turn: {:?}", file.turns);
    };
    assert_eq!(t0.ended_at, "t1-late");
    assert_eq!(t0.usage.input_tokens, 140);
    assert_eq!(t0.usage.output_tokens, 30);
    assert_eq!(t0.usage.cost_usd_ticks, Some(70));
    assert_eq!(file.session.input_tokens, 140);
    assert_eq!(file.session.output_tokens, 30);
    assert_eq!(file.session.turn_count, 1);
    assert_eq!(file.session.cost_usd_ticks, Some(70));
}

#[test]
fn resume_folds_new_process_ledger_onto_persisted_session() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(
        2,
        "t2",
        &live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 40, 10, Some(20))]),
        Some(&first),
    );

    let post_resume_1 = live(&[("grok-4", 25, 5, Some(8))]);
    file.apply_turn(3, "t3", &post_resume_1, None);

    let [_, _, t2] = file.turns.as_slice() else {
        panic!("expected three turns: {:?}", file.turns);
    };
    assert_eq!(t2.turn_number, 3);
    assert_eq!(t2.usage.input_tokens, 25);
    assert_eq!(t2.usage.output_tokens, 5);
    assert_eq!(file.session.input_tokens, 165);
    assert_eq!(file.session.output_tokens, 35);
    assert_eq!(file.session.turn_count, 3);
    assert_eq!(file.session.cost_usd_ticks, Some(78));
}

#[test]
fn resume_later_turns_use_process_local_delta() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(
        2,
        "t2",
        &live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 40, 10, Some(20))]),
        Some(&first),
    );

    let post_resume_1 = live(&[("grok-4", 25, 5, Some(8))]);
    file.apply_turn(3, "t3", &post_resume_1, None);
    file.apply_turn(
        4,
        "t4",
        &live(&[("grok-4", 25, 5, Some(8)), ("grok-4", 30, 6, Some(9))]),
        Some(&post_resume_1),
    );

    let [_, _, _, t3] = file.turns.as_slice() else {
        panic!("expected four turns: {:?}", file.turns);
    };
    assert_eq!(t3.usage.input_tokens, 30);
    assert_eq!(t3.usage.output_tokens, 6);
    assert_eq!(file.session.input_tokens, 195);
    assert_eq!(file.session.output_tokens, 41);
    assert_eq!(file.session.turn_count, 4);
    assert_eq!(file.session.cost_usd_ticks, Some(87));
}

#[test]
fn retain_turns_through_drops_later_turns_and_rebuilds_session() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(
        2,
        "t2",
        &live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 40, 10, Some(20))]),
        Some(&first),
    );
    file.retain_turns_through(1);

    let [t0] = file.turns.as_slice() else {
        panic!("expected one turn: {:?}", file.turns);
    };
    assert_eq!(t0.turn_number, 1);
    assert_eq!(file.session.input_tokens, 100);
    assert_eq!(file.session.turn_count, 1);
    assert_eq!(file.session.cost_usd_ticks, Some(50));
}

#[test]
fn turn_lookup_returns_matching_row() {
    let mut file = SessionUsageFile::new("sess-1");
    let first = live(&[("grok-4", 100, 20, Some(50))]);
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(
        2,
        "t2",
        &live(&[("grok-4", 100, 20, Some(50)), ("grok-4", 40, 10, Some(20))]),
        Some(&first),
    );

    assert_eq!(file.turn(2).unwrap().usage.input_tokens, 40);
    assert!(file.turn(3).is_none());
}

#[test]
fn covers_detects_same_process_vs_reset_ledger() {
    let bigger = live(&[("m", 10, 1, None), ("m", 5, 1, None)]);
    let smaller = live(&[("m", 5, 1, None)]);
    assert!(bigger.covers(&smaller));
    assert!(!smaller.covers(&bigger));
    assert!(smaller.covers(&UsageSummary::default()));
}

#[test]
fn usage_summary_keeps_attribution_ids_unique_when_rows_are_folded() {
    let duplicate = attribution("attempt-1");
    let mut first = UsageSummary::default();
    first.attributions.push(duplicate.clone());
    let mut second = UsageSummary::default();
    second
        .attributions
        .extend([duplicate, attribution("attempt-2")]);

    let merged = first.saturating_add(&second);
    assert_eq!(
        merged
            .attributions
            .iter()
            .map(|row| row.attempt_id.as_str())
            .collect::<Vec<_>>(),
        vec!["attempt-1", "attempt-2"]
    );

    let mut different = UsageSummary::default();
    different.attributions.push(attribution("other"));
    assert!(!different.covers(&first));
}

#[test]
fn missing_price_overlap_admits_known_usage_and_deduplicates_repeat() {
    let main_1 = completed_attribution("main-1", "main", "main-model", Some("1"), 10, 2, 10);
    let title = completed_attribution("title-1", "auxiliary", "title-model", None, 4, 2, 7);
    let main_2 = completed_attribution("main-2", "main", "main-model", Some("2"), 3, 1, 4);

    let mut baseline_ledger = UsageLedger::default();
    baseline_ledger.record_attribution(main_1.clone());
    baseline_ledger.record_attribution(title);
    let baseline = UsageSummary::from_ledger(&baseline_ledger);

    let mut incoming_ledger = UsageLedger::default();
    incoming_ledger.record_attribution(main_1);
    incoming_ledger.record_attribution(main_2);
    incoming_ledger.record_auxiliary_call("child-model", Some(&tu(5, 1)), Some(5), None, false);
    let incoming = UsageSummary::from_ledger(&incoming_ledger);

    let first = baseline
        .reconcile_overlapping_snapshot(&incoming)
        .expect("incoming snapshot overlaps the persisted main call");
    assert_eq!(first.model_calls, 4);
    assert_eq!(first.input_tokens, 22);
    assert_eq!(first.output_tokens, 6);
    assert_eq!(first.cost_usd_ticks, Some(21));
    assert!(first.cost_is_partial);
    assert!(!first.usage_is_incomplete);
    assert_eq!(first.model_usage["child-model"].model_calls, 1);
    assert_eq!(first.model_usage["child-model"].input_tokens, 5);
    assert_eq!(first.model_usage["child-model"].output_tokens, 1);
    assert_eq!(first.model_usage["child-model"].cost_usd_ticks, None);
    assert!(first.model_usage["child-model"].cost_is_partial);

    let repeated = first
        .reconcile_overlapping_snapshot(&incoming)
        .expect("the repeated snapshot still overlaps by identity");
    assert_eq!(repeated, first);

    let mut file = SessionUsageFile::new("missing-price-overlap");
    file.apply_turn(1, "t1", &baseline, None);
    file.apply_turn(2, "t2", &first, Some(&baseline));
    file.apply_turn(2, "t2-repeat", &repeated, Some(&first));

    assert_eq!(file.session.model_calls, 4);
    assert_eq!(file.session.cost_usd_ticks, Some(21));
    assert!(file.session.cost_is_partial);
    assert!(!file.session.usage_is_incomplete);
    assert_eq!(file.turn(2).unwrap().usage.model_calls, 2);
    assert_eq!(file.turn(2).unwrap().usage.input_tokens, 8);
    assert_eq!(file.turn(2).unwrap().usage.output_tokens, 2);
    assert!(file.turn(2).unwrap().usage.cost_is_partial);
    assert_eq!(file.session.attributions.len(), 3);
}

fn reported_live(calls: &[(&str, i64)]) -> UsageSummary {
    let mut ledger = UsageLedger::default();
    for (id, cost) in calls {
        let mut row = attribution(id);
        row.status = distill_chat_state::UsageCallStatus::Completed;
        row.usage = Some(tu(1, 1));
        row.usage_complete = true;
        row.cost_usd_ticks = Some(*cost);
        row.cost_basis = distill_chat_state::UsageCostBasis::Reported;
        ledger.record_attribution(row);
    }
    UsageSummary::from_ledger(&ledger)
}

fn reported_free_live(ids: &[&str]) -> UsageSummary {
    let calls: Vec<_> = ids.iter().map(|id| (*id, 0)).collect();
    reported_live(&calls)
}

#[test]
fn persistence_preserves_reported_free_cost_but_not_legacy_zero() {
    let first = reported_free_live(&["free-1"]);
    let continued = reported_free_live(&["free-1", "free-2"]);
    let mut file = SessionUsageFile::new("sess-1");
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(2, "t2", &continued, Some(&first));

    assert_eq!(file.turn(1).unwrap().usage.cost_usd_ticks, Some(0));
    assert_eq!(file.turn(2).unwrap().usage.cost_usd_ticks, Some(0));
    assert_eq!(file.session.cost_usd_ticks, Some(0));
    for usage in [
        &file.turn(1).unwrap().usage,
        &file.turn(2).unwrap().usage,
        &file.session,
    ] {
        let model = usage.model_usage.get("m").expect("free model row");
        assert_eq!(model.cost_usd_ticks, Some(0));
        assert!(!model.cost_is_partial);
    }

    let paid = reported_live(&[("paid-1", 7)]);
    let paid_and_free = first.saturating_add(&paid);
    assert_eq!(paid_and_free.cost_usd_ticks, Some(7));
    assert!(!paid_and_free.cost_is_partial);
    let model = paid_and_free
        .model_usage
        .get("m")
        .expect("paid and free model row");
    assert_eq!(model.cost_usd_ticks, Some(7));
    assert!(!model.cost_is_partial);

    let legacy_zero = UsageSummary {
        cost_usd_ticks: Some(0),
        ..UsageSummary::default()
    };
    assert_eq!(
        legacy_zero
            .saturating_add(&UsageSummary::default())
            .cost_usd_ticks,
        None
    );
    assert_eq!(
        legacy_zero
            .saturating_sub(&UsageSummary::default())
            .cost_usd_ticks,
        None
    );

    let legacy_unknown_call = UsageSummary {
        model_calls: 1,
        cost_usd_ticks: Some(0),
        ..UsageSummary::default()
    };
    let mixed = legacy_unknown_call.saturating_add(&first);
    assert_eq!(mixed.cost_usd_ticks, Some(0));
    assert!(mixed.cost_is_partial);

    let mut legacy_model = legacy_unknown_call.clone();
    legacy_model.model_usage.insert(
        "m".to_owned(),
        UsageSummary {
            model_calls: 1,
            cost_usd_ticks: Some(0),
            ..UsageSummary::default()
        },
    );
    let mixed_model = legacy_model.saturating_add(&first);
    let model = mixed_model.model_usage.get("m").expect("mixed model row");
    assert_eq!(model.cost_usd_ticks, None);
    assert!(model.cost_is_partial);
}

/// Two persisted turns plus the ledger that produced them; the child of turn 1
/// reports while turn 2 is the current row.
fn spawning_and_current_turn() -> (SessionUsageFile, UsageLedger, UsageSummary) {
    let mut ledger = UsageLedger::default();
    ledger.record_main_loop_call("parent", &tu(100, 10), Some(10), Some(5));
    let first = UsageSummary::from_ledger(&ledger);
    ledger.record_main_loop_call("parent", &tu(50, 5), Some(10), Some(5));
    let second = UsageSummary::from_ledger(&ledger);
    let mut file = SessionUsageFile::new("sess-1");
    file.apply_turn(1, "t1", &first, None);
    file.apply_turn(2, "t2", &second, Some(&first));
    (file, ledger, second)
}

#[test]
fn late_usage_lands_in_spawning_turn_once_with_unchanged_session_totals() {
    let (mut file, mut ledger, second) = spawning_and_current_turn();
    let child = completed_attribution("child-1", "main", "child", Some("1"), 7, 2, 3);
    let slice = ledger.record_subagent_usage_slice(&[], &[child], &[], false);
    let late = UsageSummary::from_ledger(&slice);
    let live = UsageSummary::from_ledger(&ledger);
    // Today's path: the next delta bills the child to the current turn.
    let mut old = file.clone();
    old.apply_turn(2, "t2-late", &live, Some(&second));

    assert!(file.apply_late_usage(1, &late, &live));
    assert!(
        file.apply_late_usage(1, &late, &live),
        "a resent attempt is ignored"
    );
    assert!(!file.apply_late_usage(9, &late, &live));

    assert_eq!(file.turns[0].usage.input_tokens, 107);
    assert_eq!(file.turns[0].usage.model_calls, 2);
    assert_eq!(file.turns[0].usage.cost_usd_ticks, Some(8));
    assert_eq!(file.turns[1].usage.input_tokens, 50);
    assert_eq!(old.turns[0].usage.input_tokens, 100);
    for summary in [&file.session, &old.session] {
        assert_eq!(summary.input_tokens, live.input_tokens);
        assert_eq!(summary.output_tokens, live.output_tokens);
        assert_eq!(summary.model_calls, live.model_calls);
        assert_eq!(summary.cost_usd_ticks, live.cost_usd_ticks);
    }
}

#[test]
fn late_usage_turn_stays_incomplete_until_its_last_pending_attempt() {
    let (mut file, mut ledger, _) = spawning_and_current_turn();
    let child = completed_attribution("child-1", "main", "child", None, 7, 2, 3);
    let pending = ["child-title".to_owned(), "child-recap".to_owned()];
    let slice = ledger.record_subagent_usage_slice(&[], &[child], &pending, false);
    assert!(file.apply_late_usage(
        1,
        &UsageSummary::from_ledger(&slice),
        &UsageSummary::from_ledger(&ledger),
    ));
    assert!(file.turns[0].usage.usage_is_incomplete);

    for (attempt_id, still_pending) in [("child-title", true), ("child-recap", false)] {
        let row = completed_attribution(attempt_id, "auxiliary", "child", None, 1, 1, 1);
        let slice = ledger.record_subagent_usage_slice(&[], &[row], &[], false);
        assert!(file.apply_late_usage(
            1,
            &UsageSummary::from_ledger(&slice),
            &UsageSummary::from_ledger(&ledger),
        ));
        assert_eq!(
            file.turns[0].usage.usage_is_incomplete, still_pending,
            "after {attempt_id}"
        );
        assert_eq!(file.session.usage_is_incomplete, still_pending);
    }
    assert_eq!(file.turns[0].usage.model_calls, 4);
    assert!(!file.turns[1].usage.usage_is_incomplete);
}
