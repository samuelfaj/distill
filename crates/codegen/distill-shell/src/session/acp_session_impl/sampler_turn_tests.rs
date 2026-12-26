// Modified for Distill by Samuel Fajreldines, 2026.
use distill_sampling_types::{SearchDateBound, ToolOverrides, WebSearchOptions, XSearchOptions};

use super::{
    CLASSIFIER_REQUEST_TOKEN_RESERVE, LengthSalvageAction, LengthSalvageStreak,
    MAX_OUTPUT_TOKEN_LIMIT_RETRIES, classifier_request_fits_context, compact_skill_tool_definition,
    resolve_configured_cutoff,
};

#[test]
fn chatgpt_requests_do_not_use_or_refresh_the_grok_session() {
    use crate::agent::auth_method::ModelByok;
    let method = agent_client_protocol::AuthMethodId::new("cached_token");
    let gate = super::SessionTokenAuthGate::new(
        Some(&method),
        ModelByok::NotByok,
        &crate::codex_auth::inference_base_url(),
    );
    assert!(!gate.active());
    let grok =
        super::SessionTokenAuthGate::new(Some(&method), ModelByok::NotByok, "https://api.x.ai/v1");
    assert!(grok.active());
}

#[test]
fn claude_requests_never_carry_the_grok_session_token() {
    use crate::agent::auth_method::ModelByok;
    let method = agent_client_protocol::AuthMethodId::new("cached_token");
    // A catalog model has no key of its own (`NotByok`), which is exactly the
    // case that used to select the Grok session bearer for api.anthropic.com.
    for byok in [ModelByok::NotByok, ModelByok::Unknown] {
        let gate =
            super::SessionTokenAuthGate::new(Some(&method), byok, "https://api.anthropic.com/v1");
        assert!(!gate.active(), "{byok:?} must not use the Grok session");
    }
}

fn x_cut(to: &str) -> XSearchOptions {
    XSearchOptions {
        date_bound: Some(SearchDateBound::new(None, Some(to.into())).unwrap()),
    }
}

/// When every sample ends with finish reason Length while tools are active, the turn salvages up to the cap and then fails.
/// The reminder is injected only on the first salvage.
#[test]
fn length_salvage_streak_proceeds_to_the_cap_then_exhausts() {
    let mut streak = LengthSalvageStreak::default();
    for n in 1..=MAX_OUTPUT_TOKEN_LIMIT_RETRIES {
        match streak.on_sample(true) {
            LengthSalvageAction::Proceed { inject_reminder } => {
                assert_eq!(
                    inject_reminder,
                    n == 1,
                    "reminder only on the first salvage"
                );
            }
            other => panic!("salvage {n} within the cap must proceed, got {other:?}"),
        }
    }
    assert!(matches!(
        streak.on_sample(true),
        LengthSalvageAction::Exhausted
    ));
}

/// A non-Length (or tool-less) sample resets the streak: a later salvage starts a fresh streak and re-injects the reminder.
#[test]
fn length_salvage_streak_resets_on_non_length_sample() {
    let mut streak = LengthSalvageStreak::default();
    for _ in 0..MAX_OUTPUT_TOKEN_LIMIT_RETRIES {
        let _ = streak.on_sample(true);
    }
    assert!(matches!(
        streak.on_sample(false),
        LengthSalvageAction::NotSalvage
    ));
    assert!(matches!(
        streak.on_sample(true),
        LengthSalvageAction::Proceed {
            inject_reminder: true
        }
    ));
}

#[test]
fn classifier_request_bound_enforces_its_reserve_with_saturating_arithmetic() {
    let window = 12_000 + CLASSIFIER_REQUEST_TOKEN_RESERVE;
    for (input, context_window, expected) in [
        (12_000, window, true),
        (12_001, window, false),
        (u64::MAX, u64::MAX, false),
    ] {
        assert_eq!(
            classifier_request_fits_context(input, context_window),
            expected
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn route_capacity_parser_and_admission_preserve_parent_window() {
    use super::super::compaction::{
        configured_output_token_budget, error_context_window, explicit_provider_context_window,
    };
    use super::super::compaction_config::{
        SUPPRESS_AUTH, SUPPRESS_NONE, SUPPRESS_STICKY, SUPPRESS_TURN,
    };
    use super::super::support::create_test_actor;
    use distill_sampler::{SamplerConfig, SamplingErrorInfo, SamplingErrorKind};
    use distill_sampling_types::ConversationRequest;
    use std::num::NonZeroU64;
    use std::sync::Arc;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let actor = Arc::new(
                create_test_actor(99_741, 262_144, 85, gateway_tx, persistence_tx).await,
            );
            let route = SamplerConfig {
                base_url: "https://api.deepinfra.com/v1".to_owned(),
                model: "deepinfra/unknown-model".to_owned(),
                context_window: 262_144,
                max_completion_tokens: Some(32_768),
                ..Default::default()
            };
            let request = ConversationRequest::default();

            assert!(actor
                .route_request_overflow_trigger(&request, Some(&route))
                .await
                .is_none(),
                "the selected route's 262K envelope must fit before provider feedback"
            );
            assert_eq!(configured_output_token_budget(&request, &route), Some(32_768));

            // The raw DeepInfra error supplies the actual endpoint limit even
            // though the selected route and parent window are both 262K.
            let raw = "Upstream error from DeepInfra: Requested token count exceeds the model's maximum context length of 131072 tokens. You requested a total of 132509 tokens: 99741 tokens from the input messages and 32768 tokens for the completion. Please reduce the number of tokens in the input messages or the completion to fit within the limit.";
            let error = SamplingErrorInfo {
                kind: SamplingErrorKind::Api,
                status_code: Some(400),
                message: raw.to_owned(),
                is_retryable: false,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
                model_metadata: None,
                empty_response_context: None,
                doom_loop_triggers: None,
                doom_loop_aborted_at_chunk: None,
                credential: distill_sampling_types::SentCredential::Unknown,
            };
            assert_eq!(explicit_provider_context_window(raw), Some(131_072));
            assert_eq!(error_context_window(&error, Some(&route)), Some(131_072));
            actor.remember_observed_route_context_cap(&error, Some(&route), Some("wire-model"));
            let learned_route = actor
                .route_with_observed_context_cap(Some(&route), Some("wire-model"))
                .expect("authoritative overflow must bind the exact route cap");
            assert_eq!(learned_route.context_window, 131_072);
            assert!(
                actor
                    .route_with_observed_context_cap(Some(&route), None)
                    .is_none(),
                "the route config model must not stand in for the actual wire model"
            );
            let mut other_endpoint = route.clone();
            other_endpoint.base_url = "https://other.example/v1".to_owned();
            assert!(
                actor
                    .route_with_observed_context_cap(Some(&other_endpoint), Some("wire-model"))
                    .is_none(),
                "a different wire endpoint must not inherit the observed cap"
            );
            let mut other_model = route.clone();
            other_model.model = "other-model".to_owned();
            assert!(
                actor
                    .route_with_observed_context_cap(Some(&other_model), Some("other-model"))
                    .is_none(),
                "a different model must not inherit the observed cap"
            );
            let mut other_backend = route.clone();
            other_backend.api_backend = distill_sampling_types::ApiBackend::Responses;
            assert!(
                actor
                    .route_with_observed_context_cap(Some(&other_backend), Some("wire-model"))
                    .is_none(),
                "a different backend must not inherit the observed cap"
            );
            let mut auth_error = error.clone();
            auth_error.kind = SamplingErrorKind::Auth;
            auth_error.status_code = Some(401);
            assert!(
                !actor
                    .should_compact_on_error_for_route(&auth_error, Some(&route), Some(32_768))
                    .await,
                "route capacity evidence must not steal the auth recovery path"
            );
            let mut rate_error = error.clone();
            rate_error.kind = SamplingErrorKind::RateLimited;
            rate_error.status_code = Some(429);
            assert!(
                !actor
                    .should_compact_on_error_for_route(&rate_error, Some(&route), Some(32_768))
                    .await,
                "route capacity evidence must not steal the rate-limit recovery path"
            );
            assert_eq!(
                actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("parent config")
                    .context_window,
                NonZeroU64::new(262_144).expect("non-zero parent cap")
            );

            let mut near_boundary_route = route.clone();
            near_boundary_route.context_window = 134_000;
            let trigger = actor
                .route_request_overflow_trigger(&request, Some(&near_boundary_route))
                .await
                .expect("input plus effective output plus margin must reject near the cap");
            assert_eq!(trigger.tokens_used, 99_741);

            let mut input_only_route = route.clone();
            input_only_route.context_window = 100_000;
            input_only_route.max_completion_tokens = None;
            assert!(actor
                .route_request_overflow_trigger(&request, Some(&input_only_route))
                .await
                .is_some(), "unknown output cannot bypass a known input overflow");

            for suppression in [SUPPRESS_AUTH, SUPPRESS_STICKY, SUPPRESS_TURN] {
                actor
                    .compaction
                    .auto_compact_suppressed
                    .store(suppression, std::sync::atomic::Ordering::Relaxed);
                let error = actor
                    .preflight_route_context(&request, Some(&input_only_route), false)
                    .await
                    .expect_err("known overflow under suppression must be local");
                assert_eq!(
                    crate::sampling::error::error_code_from_data(&error),
                    Some(crate::extensions::notification::CONTEXT_LENGTH_ERROR_TYPE),
                    "suppression {suppression} must not dispatch a known-impossible request"
                );
            }
            actor
                .compaction
                .auto_compact_suppressed
                .store(SUPPRESS_NONE, std::sync::atomic::Ordering::Relaxed);

            for form in [
                "maximum context length is 131072 tokens",
                "maximum context length of 131072 tokens",
                "context window: 131072",
            ] {
                assert_eq!(explicit_provider_context_window(form), Some(131_072), "{form}");
            }
            assert_eq!(
                explicit_provider_context_window(
                    "requested total 132509: 99741 input and 32768 completion"
                ),
                None,
                "request counters are not endpoint capacity"
            );
            assert_eq!(
                explicit_provider_context_window("deepinfra/model-131072"),
                None,
                "model digits are not endpoint capacity"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn sampler_preparation_keeps_one_million_parent_when_utility_is_confident() {
    use super::super::support::create_test_actor;
    use distill_sampling_types::{ApiBackend, ReasoningEffort};
    use std::num::NonZeroU64;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            let home = tempfile::tempdir().expect("test Jev home");
            std::fs::write(
                home.path().join("config.toml"),
                "[jev.ladder]\nb2_local_model = true\ne_cheap_compress = true\ne_cheap_task = false\ne_crushers = false\ne_importance = false\ne_read_reuse = false\nd2_big_output_retention = false\n",
            )
            .expect("write test Jev config");
            let _home = distill_test_support::EnvGuard::set("GROK_HOME", home.path());
            let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut actor = create_test_actor(0, 1_000_000, 85, gateway_tx, persistence_tx).await;

            let mut utility = crate::agent::config::ModelEntry::fallback(
                "utility-model",
                &crate::agent::config::EndpointsConfig::default(),
            );
            utility.info.base_url = "https://utility.example/v1".to_owned();
            utility.info.context_window = NonZeroU64::new(262_144).expect("utility window");
            utility.info.api_backend = ApiBackend::ChatCompletions;
            utility.api_key = Some("utility-test-key".to_owned());
            actor
                .models_manager
                .insert_test_entry("utility-model", utility);

            let mut config = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            config.context_window = NonZeroU64::new(1_000_000).expect("parent window");
            config.max_completion_tokens = Some(131_072);
            config.reasoning_effort = Some(ReasoningEffort::High);
            actor.chat_state_handle.update_sampling_config(config);
            actor
                .jev_effort_auto
                .store(true, std::sync::atomic::Ordering::Relaxed);
            crate::jev::set_test_local_config(crate::agent::config::JevLocalConfig {
                model: Some("utility-model".to_owned()),
                max_context_tokens: Some(262_144),
                min_capability: Some(0.98),
                ..Default::default()
            });
            crate::jev::set_test_decision_answers([Some({
                let answers = [
                    (
                        distill_workspace::jev::catalog::routing::LOCAL_CAPABLE_QUESTION,
                        0.99,
                    ),
                    (
                        distill_workspace::jev::catalog::routing::LOCAL_CONTEXT_QUESTION,
                        0.01,
                    ),
                    (
                        distill_workspace::jev::catalog::routing::LOCAL_FRONTIER_QUESTION,
                        0.01,
                    ),
                ]
                .into_iter()
                .map(|(question, noul)| {
                    (
                        question.to_owned(),
                        distill_workspace::jev::Answer::Noul { noul },
                    )
                })
                .collect();
                distill_workspace::jev::JevAnswerSet {
                    model: "test-decision-model".to_owned(),
                    answers,
                    usage: Default::default(),
                    request_id: Some("test-decision".to_owned()),
                    latency_ms: 0,
                }
            })]);

            let prepared = actor.prepare_sampler_for_turn().await;
            assert_eq!(prepared.model, "test");
            assert_eq!(prepared.context_window, 1_000_000);
            assert_eq!(prepared.max_completion_tokens, Some(131_072));
            assert_eq!(prepared.reasoning_effort, Some(ReasoningEffort::High));
            assert_eq!(
                crate::jev::test_decision_answers_remaining(),
                1,
                "utility confidence must not invoke whole-agent model routing"
            );
            let signals = actor
                .signals_handle()
                .snapshot()
                .await
                .expect("signals actor should be alive");
            assert_eq!(signals.active_model_id.as_deref(), Some("test"));
            assert_eq!(signals.active_context_window_tokens, Some(1_000_000));

            crate::jev::clear_test_decision_answers();
            crate::jev::clear_test_local_config();
        })
        .await;
}

/// On a backend whose cache is keyed by effort, changing effort between rounds
/// of one turn re-read the whole prompt uncached (74% full misses on ChatGPT).
/// A later round keeps the effort the turn chose, even over the configured
/// default; an explicit effort still wins.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn later_rounds_of_a_turn_keep_its_effort_on_an_effort_keyed_cache() {
    use super::super::jev_ledger::{EFFORT_SWITCH_FREE_PROMPT_TOKENS, TurnRoute};
    use super::super::support::create_test_actor;
    use distill_sampling_types::{ApiBackend, ReasoningEffort};
    use std::sync::atomic::Ordering;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            crate::jev::set_test_decision_answers([]);
            let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let actor = create_test_actor(0, 1_000_000, 85, gateway_tx, persistence_tx).await;
            let mut config = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            config.api_backend = ApiBackend::Responses;
            config.reasoning_effort = Some(ReasoningEffort::High);
            actor.chat_state_handle.update_sampling_config(config);
            actor.jev_effort_auto.store(true, Ordering::Relaxed);
            {
                let mut ledger = actor.jev_ledger.borrow_mut();
                ledger.anchor_turn_route(
                    actor.current_turn_number.get(),
                    "test",
                    TurnRoute {
                        model: "test".to_owned(),
                        effort: Some(ReasoningEffort::Low),
                    },
                    actor.execution_mode.load(),
                );
                ledger.note_round("test", Some("low".to_owned()));
                ledger.add_usage(EFFORT_SWITCH_FREE_PROMPT_TOKENS * 4, 100);
            }

            let prepared = actor.prepare_sampler_for_turn().await;
            assert_eq!(prepared.model, "test");
            assert_eq!(
                prepared.reasoning_effort,
                Some(ReasoningEffort::Low),
                "the turn's chosen effort holds the cache, not the configured default"
            );

            actor.jev_effort_auto.store(false, Ordering::Relaxed);
            let prepared = actor.prepare_sampler_for_turn().await;
            assert_eq!(
                prepared.reasoning_effort,
                Some(ReasoningEffort::High),
                "an explicit effort always wins over the kept route"
            );
            crate::jev::clear_test_decision_answers();
        })
        .await;
}

#[test]
#[serial_test::serial]
fn tier_routing_does_not_replace_the_session_model() {
    crate::agent::account_routing::tests::isolated(
        "session::acp_session::sampler_turn::tests::tier_routing_does_not_replace_the_session_model",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all().build().unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                use super::super::jev_ledger::TurnRoute;
                use crate::agent::account_routing::{self, tests::NamedAccounts};
                use distill_tool_types::ExecutionMode;

                let fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                fixture.routing(crate::accounts::AutoStrategy::OrderedFirst, false);
                let legacy = fixture.store.credential_path("legacy-chatgpt").unwrap();
                std::fs::copy(fixture.store.credential_path("one").unwrap(), &legacy).unwrap();
                std::fs::create_dir_all(legacy.parent().unwrap().join("accounts/legacy-chatgpt")).unwrap();
                fixture.quota("legacy-chatgpt", Some(50.0));
                let actor = super::super::support::plain_actor().await;
                for (id, entry) in &fixture.models {
                    actor.models_manager.insert_test_entry(id, entry.clone());
                }
                let main = account_routing::select_startup_config(
                    &fixture.base(), &fixture.models, true,
                ).await.unwrap();
                actor.persist_account_config(&main).await.unwrap();
                actor.execution_mode.store_auto(ExecutionMode::Ultrafast);
                actor.jev_effort_auto.store(true, std::sync::atomic::Ordering::Relaxed);
                crate::jev::set_test_decision_answers([]);
                {
                    let mut ledger = actor.jev_ledger.borrow_mut();
                    ledger.anchor_turn_route(actor.current_turn_number.get(), "gpt-6.1-sol",
                        TurnRoute { model: "gpt-6-luna".into(), effort: None },
                        ExecutionMode::Ultrafast);
                    ledger.tier_route_slug = Some("gpt-6-luna".into());
                }
                let fast = actor.prepare_sampler_for_turn().await;
                assert_eq!(fast.model, "gpt-6-luna");
                assert_eq!(actor.chat_state_handle.get_sampling_config().await.unwrap().model,
                    "gpt-6.1-sol", "a temporary worker must not replace the selected main model");
                let saved = account_routing::load_session_config(&actor.session_info, &fixture.models)
                    .await.unwrap().unwrap();
                assert_eq!(saved.model, "gpt-6.1-sol");

                assert!(actor.execution_mode.pick_auto(ExecutionMode::Ultracode));
                let careful = actor.prepare_sampler_for_turn().await;
                assert_eq!(careful.model, "gpt-6.1-sol",
                    "a later careful action returns to the session's main model");
                crate::jev::clear_test_decision_answers();
            });
        },
    );
}

#[tokio::test(flavor = "current_thread")]
async fn route_preflight_keeps_mid_salvage_terminal_without_rewrite_or_usage() {
    use super::super::TurnParkState;
    use super::super::support::create_test_actor;
    use distill_sampling_types::{ConversationItem, ConversationRequest};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            let account_home = tempfile::tempdir().expect("test account home");
            let _accounts =
                crate::accounts::test_home::TestHomeGuard::new(account_home.path());
            crate::jev::set_test_decision_answers([]);
            crate::jev::set_test_local_config(Default::default());

            let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut actor =
                create_test_actor(95_000, 100_000, 85, gateway_tx, persistence_tx).await;
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("source context"),
                ConversationItem::user("continue the unfinished work"),
                ConversationItem::assistant("joined report"),
            ]);
            actor.chat_state_handle.record_token_usage(95_000);
            let actor = Arc::new(actor);
            let before_conversation =
                serde_json::to_value(actor.chat_state_handle.get_conversation().await)
                    .expect("serializable conversation");
            let before_usage = actor
                .chat_state_handle
                .try_get_session_usage()
                .await
                .expect("session usage");
            let mut request = ConversationRequest::default();
            request.max_output_tokens = Some(10_000);
            let mut budget = actor.rate_limit_wait_budget(None);

            let result = actor
                .run_turn_via_sampler(
                    request,
                    &mut budget,
                    super::super::support::transient_state(0, true),
                    true,
                    TurnParkState::Fresh,
                )
                .await;
            let error = match result {
                Err(error) => error,
                Ok(_) => panic!("oversize salvage must terminate before dispatch"),
            };
            assert!(
                crate::sampling::error::is_max_tokens_turn_error(&error),
                "mid-salvage refusal must keep the max-tokens classification: {error:?}"
            );
            assert_eq!(
                error
                    .data
                    .as_ref()
                    .and_then(|data| data.get(crate::sampling::error::SALVAGE_CAUSE_KEY))
                    .and_then(|value| value.as_str()),
                Some(crate::sampling::error::SALVAGE_CAUSE_OVERFLOW)
            );
            assert!(!actor.route_overflow_recovery_armed());
            assert_eq!(
                actor.compaction.count.load(Ordering::Relaxed),
                0,
                "salvage overflow must not rewrite the conversation"
            );
            assert_eq!(
                serde_json::to_value(actor.chat_state_handle.get_conversation().await)
                    .expect("serializable conversation after preflight"),
                before_conversation,
                "source/report must survive the quiet salvage termination"
            );
            assert_eq!(
                actor
                    .chat_state_handle
                    .try_get_session_usage()
                    .await
                    .expect("session usage after preflight"),
                before_usage,
                "a pre-dispatch refusal must not invent usage"
            );
            crate::jev::clear_test_decision_answers();
            crate::jev::clear_test_local_config();
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn route_preflight_keeps_budgeted_children_local_without_compaction_or_usage() {
    use super::super::TurnParkState;
    use super::super::support::{create_test_actor, transient_state};
    use distill_sampling_types::ConversationRequest;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            let account_home = tempfile::tempdir().expect("test account home");
            let _accounts =
                crate::accounts::test_home::TestHomeGuard::new(account_home.path());
            crate::jev::set_test_decision_answers([]);
            crate::jev::set_test_local_config(Default::default());

            for (task_output_budget, retry_only_before_output) in [(true, false), (false, true)] {
                let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
                let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
                let mut actor =
                    create_test_actor(95_000, 100_000, 85, gateway_tx, persistence_tx).await;
                let output_budget = task_output_budget
                    .then(|| crate::tools::tool_context::TaskOutputTokenBudget::limited(1_000));
                actor.tool_context.task_output_token_budget = output_budget.clone();
                actor.tool_context.sampler_retry_only_before_output = retry_only_before_output;
                let actor = Arc::new(actor);
                let mut request = ConversationRequest::default();
                request.max_output_tokens = Some(10_000);
                let mut budget = actor.rate_limit_wait_budget(None);

                let result = actor
                    .run_turn_via_sampler(
                        request,
                        &mut budget,
                        transient_state(0, true),
                        false,
                        TurnParkState::Fresh,
                    )
                    .await;
                let error = match result {
                    Err(error) => error,
                    Ok(_) => panic!("workflow child must fail locally before dispatch"),
                };
                assert_eq!(
                    crate::sampling::error::error_code_from_data(&error),
                    Some(crate::extensions::notification::CONTEXT_LENGTH_ERROR_TYPE)
                );
                assert!(!actor.route_overflow_recovery_armed());
                assert_eq!(actor.compaction.count.load(Ordering::Relaxed), 0);
                assert_eq!(
                    actor
                        .chat_state_handle
                        .try_get_session_usage()
                        .await
                        .expect("session usage after local failure")
                        .attributions
                        .len(),
                    0,
                    "a pre-dispatch refusal must not create a paid-attempt row"
                );
                if let Some(output_budget) = output_budget {
                    assert_eq!(
                        output_budget.usage(),
                        (0, false),
                        "a pre-dispatch refusal must not exhaust the output grant"
                    );
                }
            }

            crate::jev::clear_test_decision_answers();
            crate::jev::clear_test_local_config();
        })
        .await;
}

#[test]
fn learned_route_cap_bounds_catalogue_output_on_the_real_builder_path() {
    use super::super::support::{
        create_test_actor, drain_gateway, drain_persistence, transient_state,
    };
    use super::super::{SamplerTurnOutcome, TurnParkState};
    use distill_sampler::{RetryPolicy, SamplerActor, SamplerConfig, SamplingErrorInfo};
    use distill_sampling_types::{ApiBackend, ConversationItem};
    use distill_test_support::sse::responses_api_script_exact;
    use distill_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse};
    use std::num::NonZeroU64;
    use std::sync::Arc;
    use tokio::task::LocalSet;

    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime");
            LocalSet::new().block_on(&runtime, async {
                let account_home = tempfile::tempdir().expect("test account home");
                let _accounts =
                    crate::accounts::test_home::TestHomeGuard::new(account_home.path());
                crate::jev::set_test_decision_answers([]);
                crate::jev::set_test_local_config(Default::default());

                let server = MockInferenceServer::start_with_models(vec![
                    MockModelEntry::new("test").with_api_backend("responses"),
                ])
                .await
                .expect("mock server");
                server.enqueue_response(
                    "/v1/responses",
                    ScriptedResponse::sse(responses_api_script_exact("bounded success", "test")),
                );

                let sampling_cfg = SamplerConfig {
                    api_key: Some("test-key".to_owned()),
                    base_url: server.url(),
                    model: "test".to_owned(),
                    api_backend: ApiBackend::Responses,
                    context_window: 262_144,
                    max_completion_tokens: Some(131_072),
                    max_retries: Some(0),
                    idle_timeout_secs: Some(30),
                    ..Default::default()
                };
                let (sampler_event_tx, mut sampler_event_rx) =
                    tokio::sync::mpsc::unbounded_channel::<distill_sampler::SamplingEvent>();
                let sampler_handle = SamplerActor::spawn(
                    sampling_cfg,
                    RetryPolicy {
                        max_retries: 0,
                        ..Default::default()
                    },
                    sampler_event_tx,
                );
                let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
                drain_gateway(gateway_rx);
                let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel();
                drain_persistence(persistence_rx);
                let mut actor =
                    create_test_actor(49_646, 262_144, 85, gateway_tx, persistence_tx).await;
                actor.sampler_handle = sampler_handle;
                actor.max_retries = 0;
                actor.transient_retry_enabled = true;
                let mut parent_config = actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("parent config");
                parent_config.base_url = server.url();
                parent_config.api_backend = ApiBackend::Responses;
                parent_config.model = "test".to_owned();
                parent_config.max_completion_tokens = Some(131_072);
                actor
                    .chat_state_handle
                    .update_sampling_config(parent_config.clone());

                actor.chat_state_handle.replace_conversation(vec![
                    ConversationItem::system("system"),
                    ConversationItem::user("continue the goal"),
                ]);
                let mut budget_config = parent_config.clone();
                budget_config.context_window = NonZeroU64::new(100_000).unwrap();
                budget_config.max_completion_tokens = Some(8_192);
                actor
                    .chat_state_handle
                    .update_sampling_config(budget_config);
                actor.chat_state_handle.record_token_usage(80_000);
                let budget_request = actor
                    .chat_state_handle
                    .build_request(
                        Vec::new(),
                        None,
                        false,
                        None,
                        actor.session_id_string(),
                        "budgeted-builder".to_owned(),
                    )
                    .await
                    .expect("budgeted request from the production builder");
                assert_eq!(budget_request.max_output_tokens, None);
                actor.tool_context.task_output_token_budget = Some(
                    crate::tools::tool_context::TaskOutputTokenBudget::limited(50_000),
                );
                let configured_output_tokens = actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("budget config")
                    .max_completion_tokens;
                let child_output_tokens = actor
                    .tool_context
                    .clamp_task_model_request(
                        budget_request.max_output_tokens,
                        configured_output_tokens,
                    )
                    .expect("child grant must remain available");
                assert_eq!(configured_output_tokens, Some(8_192));
                assert_eq!(child_output_tokens, Some(8_192));
                assert!(
                    80_000 + u64::from(child_output_tokens.unwrap()) + 2_048 <= 100_000,
                    "the configured child ceiling must fit the concrete 80K/100K request"
                );
                actor.tool_context.task_output_token_budget = None;
                actor
                    .chat_state_handle
                    .update_sampling_config(parent_config.clone());
                actor.chat_state_handle.record_token_usage(49_646);

                let route = actor.reconstruct_full_config().await;
                let error = SamplingErrorInfo {
                    kind: distill_sampler::SamplingErrorKind::Api,
                    status_code: Some(400),
                    message: "maximum context length of 131072 tokens".to_owned(),
                    is_retryable: false,
                    retry_after_secs: None,
                    should_retry: None,
                    error_code: None,
                    model_metadata: None,
                    empty_response_context: None,
                    doom_loop_triggers: None,
                    doom_loop_aborted_at_chunk: None,
                    credential: distill_sampling_types::SentCredential::Unknown,
                };
                actor.remember_observed_route_context_cap(&error, Some(&route), Some("test"));
                let learned_route = actor
                    .route_with_observed_context_cap(Some(&route), Some("test"))
                    .expect("authoritative serving cap must bind this exact route");
                assert_eq!(learned_route.context_window, 131_072);

                let mut request = actor
                    .chat_state_handle
                    .build_request(
                        Vec::new(),
                        None,
                        false,
                        None,
                        actor.session_id_string(),
                        "catalogue-ceiling-bound".to_owned(),
                    )
                    .await
                    .expect("request from the production chat-state builder");
                assert_eq!(
                    request.max_output_tokens, None,
                    "the builder must not turn the catalogue ceiling into a caller pin"
                );
                let mut explicit_request = request.clone();
                explicit_request.max_output_tokens = Some(32_768);
                actor.chat_state_handle.record_token_usage(99_741);
                assert!(
                    actor
                        .route_request_overflow_trigger(&explicit_request, Some(&learned_route))
                        .await
                        .is_some(),
                    "an explicit output pin must retain the 99741/32768-style overflow guard"
                );
                actor.chat_state_handle.record_token_usage(49_646);

                let actor = Arc::new(actor);
                let drainer = actor.clone();
                tokio::task::spawn_local(async move {
                    while let Some(event) = sampler_event_rx.recv().await {
                        drainer.handle_sampling_event(event).await;
                    }
                });
                let mut budget = actor.rate_limit_wait_budget(None);
                let result = actor
                    .run_turn_via_sampler(
                        request,
                        &mut budget,
                        transient_state(0, true),
                        false,
                        TurnParkState::Fresh,
                    )
                    .await;
                assert!(
                    matches!(result, Ok(SamplerTurnOutcome::Response(..))),
                    "bounded catalogue output must reach the provider without compaction; {}",
                    server.request_log_summary()
                );
                let response_requests: Vec<_> = server
                    .request_bodies()
                    .into_iter()
                    .filter(|body| body.get("model").is_some())
                    .collect();
                assert_eq!(response_requests.len(), 1, "one real provider request");
                assert_eq!(
                    response_requests[0]
                        .get("max_output_tokens")
                        .and_then(|value| value.as_u64()),
                    Some(76_462),
                    "wire output must be 131072 - 49646 input - 10% input margin"
                );
                assert_eq!(
                    response_requests[0]
                        .get("model")
                        .and_then(|model| model.as_str()),
                    Some("test")
                );
                assert_eq!(
                    actor
                        .compaction
                        .count
                        .load(std::sync::atomic::Ordering::Relaxed),
                    0,
                    "the low-input learned-cap request must not pay for compaction"
                );
                assert_eq!(
                    server
                        .requests()
                        .into_iter()
                        .filter(|entry| entry.path == "/v1/responses")
                        .count(),
                    1,
                    "the bounded request must use the selected Responses endpoint once"
                );
                crate::jev::clear_test_decision_answers();
                crate::jev::clear_test_local_config();
            });
        })
        .expect("spawn large-stack test thread")
        .join()
        .expect("test thread");
}

#[test]
fn deepinfra_overflow_compacts_rebuilds_once_and_allows_later_growth() {
    use super::super::support::{
        create_test_actor, drain_gateway, drain_persistence, transient_state,
    };
    use super::super::{SamplerTurnOutcome, TurnParkState};
    use distill_sampler::{RetryPolicy, SamplerActor, SamplerConfig};
    use distill_sampling_types::{ApiBackend, ConversationItem};
    use distill_test_support::sse::responses_api_script_exact;
    use distill_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse};
    use std::sync::Arc;
    use tokio::task::LocalSet;

    const RAW_OVERFLOW: &str = "Upstream error from DeepInfra: Requested token count exceeds the model's maximum context length of 131072 tokens. You requested a total of 132509 tokens: 99741 tokens from the input messages and 32768 tokens for the completion. Please reduce the number of tokens in the input messages or the completion to fit within the limit.";

    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime");
            LocalSet::new().block_on(&runtime, async {
            let account_home = tempfile::tempdir().expect("test account home");
            let _accounts =
                crate::accounts::test_home::TestHomeGuard::new(account_home.path());
            // The real Jev chooser must not run from this sampler seam test:
            // an exhausted test queue returns None without a provider call.
            crate::jev::set_test_decision_answers([]);
            crate::jev::set_test_local_config(Default::default());

            let server = MockInferenceServer::start_with_models(vec![
                MockModelEntry::new("test").with_api_backend("responses"),
            ])
            .await
            .expect("mock server");
            let summary = "Summary of prior work. ".repeat(40);
            let overflow = || {
                ScriptedResponse::json(
                    400,
                    serde_json::json!({
                        "error": {
                            "type": "invalid_request_error",
                            "message": RAW_OVERFLOW,
                        }
                    }),
                )
            };
            server.enqueue_response("/v1/responses", overflow());
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_script_exact(&summary, "test")),
            );
            server.enqueue_response("/v1/responses", overflow());

            let sampling_cfg = SamplerConfig {
                api_key: Some("test-key".to_owned()),
                base_url: server.url(),
                model: "test".to_owned(),
                api_backend: ApiBackend::Responses,
                context_window: 262_144,
                max_completion_tokens: Some(32_768),
                max_retries: Some(0),
                idle_timeout_secs: Some(30),
                ..Default::default()
            };
            let (sampler_event_tx, sampler_event_rx) =
                tokio::sync::mpsc::unbounded_channel::<distill_sampler::SamplingEvent>();
            let sampler_handle = SamplerActor::spawn(
                sampling_cfg,
                RetryPolicy {
                    max_retries: 0,
                    ..Default::default()
                },
                sampler_event_tx,
            );
            let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            drain_gateway(gateway_rx);
            let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            drain_persistence(persistence_rx);
            let mut actor =
                create_test_actor(99_741, 262_144, 85, gateway_tx, persistence_tx).await;
            actor.sampler_handle = sampler_handle;
            actor.max_retries = 0;
            actor.transient_retry_enabled = true;
            let mut parent_config = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("parent config");
            parent_config.base_url = server.url();
            parent_config.api_backend = ApiBackend::Responses;
            parent_config.model = "test".to_owned();
            parent_config.max_completion_tokens = Some(32_768);
            actor.chat_state_handle.update_sampling_config(parent_config);
            assert_eq!(
                actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("updated parent config")
                    .base_url,
                server.url(),
                "the fake actor must use the scripted server before entering the turn"
            );
            let filler = "x".repeat(8_000);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("system"),
                ConversationItem::user(format!("prior work {filler}")),
                ConversationItem::assistant(format!("prior result {filler}")),
                ConversationItem::user("continue the long-running goal"),
            ]);
            actor.chat_state_handle.record_token_usage(99_741);

            let actor = Arc::new(actor);
            {
                let drainer = actor.clone();
                let mut sampler_event_rx = sampler_event_rx;
                tokio::task::spawn_local(async move {
                    while let Some(event) = sampler_event_rx.recv().await {
                        drainer.handle_sampling_event(event).await;
                    }
                });
            }

            // Exercise the production sampler/recovery seam directly. The
            // outer turn loop rebuilds this same request after receiving the
            // CompactAndResubmit outcome.
            let mut budget = actor.rate_limit_wait_budget(None);
            let first_result = actor
                .run_turn_via_sampler(
                    actor
                        .chat_state_handle
                        .build_request(
                            Vec::new(),
                            None,
                            false,
                            None,
                            actor.session_id_string(),
                            "overflow-recovery".to_owned(),
                        )
                        .await
                        .expect("initial request"),
                    &mut budget,
                    transient_state(0, true),
                    false,
                    TurnParkState::Fresh,
                )
                .await;
            match first_result {
                Ok(SamplerTurnOutcome::CompactAndResubmit) => {}
                Ok(SamplerTurnOutcome::Response(..)) => {
                    panic!(
                        "outcome=Response; the scripted overflow unexpectedly returned a response; {}",
                        server.request_log_summary()
                    )
                }
                Ok(SamplerTurnOutcome::RefreshAuthAndResubmit { .. }) => {
                    panic!(
                        "outcome=RefreshAuthAndResubmit; the scripted overflow unexpectedly entered auth recovery; {}",
                        server.request_log_summary()
                    )
                }
                Ok(SamplerTurnOutcome::RetryTransient { .. }) => {
                    panic!(
                        "outcome=RetryTransient; the scripted overflow unexpectedly entered transient retry; {}",
                        server.request_log_summary()
                    )
                }
                Err(error) => panic!(
                    "outcome=Err; the first provider overflow did not compact: {error}; {}",
                    server.request_log_summary()
                ),
            }
            let response_requests: Vec<_> = server
                .request_bodies()
                .into_iter()
                .filter(|body| body.get("model").is_some())
                .collect();
            assert_eq!(response_requests.len(), 2, "main overflow plus real compaction");
            assert_ne!(
                response_requests[0], response_requests[1],
                "the compaction request must differ from the failed main request"
            );
            assert_eq!(
                response_requests[1]
                    .get("max_output_tokens")
                    .and_then(|value| value.as_u64()),
                Some(32_768),
                "the real compaction dispatch must carry the effective output budget"
            );
            assert!(
                response_requests
                    .iter()
                    .all(|body| body.get("model").and_then(|model| model.as_str()) == Some("test")),
                "every selected provider request must stay pinned to test; {}",
                server.request_log_summary()
            );
            assert!(
                server
                    .requests()
                    .iter()
                    .filter(|entry| entry.path.contains("/v1/responses"))
                    .all(|entry| entry.path == "/v1/responses"),
                "the recovery seam must use the scripted Responses endpoint; {}",
                server.request_log_summary()
            );
            let parent_after_compaction = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("parent config after compaction");
            assert_eq!(parent_after_compaction.model, "test");
            assert_eq!(parent_after_compaction.api_backend, ApiBackend::Responses);
            assert_eq!(parent_after_compaction.context_window.get(), 262_144);
            assert_eq!(parent_after_compaction.max_completion_tokens, Some(32_768));
            let route_after_compaction = actor.reconstruct_full_config().await;
            assert_eq!(
                actor
                    .route_with_observed_context_cap(
                        Some(&route_after_compaction),
                        Some("test"),
                    )
                    .expect("the provider overflow must be remembered for this route")
                    .context_window,
                131_072,
                "the learned serving ceiling must not mutate the parent model config"
            );

            let rebuilt_request = actor
                .chat_state_handle
                .build_request(
                    Vec::new(),
                    None,
                    false,
                    None,
                    actor.session_id_string(),
                    "overflow-recovery-rebuilt".to_owned(),
                )
                .await
                .expect("rebuilt request");
            let second_result = actor
                .run_turn_via_sampler(
                    rebuilt_request,
                    &mut budget,
                    transient_state(0, true),
                    false,
                    TurnParkState::Fresh,
                )
                .await;
            assert_eq!(
                server
                    .request_bodies()
                    .into_iter()
                    .filter(|body| body.get("model").is_some())
                    .count(),
                3,
                "original overflow, one compaction request, and one rebuilt retry"
            );
            let response_requests: Vec<_> = server
                .request_bodies()
                .into_iter()
                .filter(|body| body.get("model").is_some())
                .collect();
            match second_result {
                Err(_) => {}
                Ok(SamplerTurnOutcome::Response(..)) => panic!(
                    "outcome=Response; same impossible episode was dispatched as success; {}",
                    server.request_log_summary()
                ),
                Ok(SamplerTurnOutcome::CompactAndResubmit) => panic!(
                    "outcome=CompactAndResubmit; same impossible episode compacted twice; {}",
                    server.request_log_summary()
                ),
                Ok(SamplerTurnOutcome::RefreshAuthAndResubmit { .. }) => panic!(
                    "outcome=RefreshAuthAndResubmit; same impossible episode entered auth recovery; {}",
                    server.request_log_summary()
                ),
                Ok(SamplerTurnOutcome::RetryTransient { .. }) => panic!(
                    "outcome=RetryTransient; same impossible episode entered transient retry; {}",
                    server.request_log_summary()
                ),
            }
            assert_ne!(
                response_requests[0].get("input"),
                response_requests[2].get("input"),
                "the impossible request input must not be resent unchanged after compaction"
            );
            assert!(actor.route_overflow_recovery_armed());

            server.set_response("later successful goal progress");
            let later_result = actor
                .run_turn_via_sampler(
                    actor
                        .chat_state_handle
                        .build_request(
                            Vec::new(),
                            None,
                            false,
                            None,
                            actor.session_id_string(),
                            "later-progress".to_owned(),
                        )
                        .await
                        .expect("later request"),
                    &mut budget,
                    transient_state(0, true),
                    false,
                    TurnParkState::Fresh,
                )
                .await;
            match later_result {
                Ok(SamplerTurnOutcome::Response(..)) => {}
                Ok(SamplerTurnOutcome::CompactAndResubmit) => panic!(
                    "outcome=CompactAndResubmit; later progress did not reach the provider; {}",
                    server.request_log_summary()
                ),
                Ok(SamplerTurnOutcome::RefreshAuthAndResubmit { .. }) => panic!(
                    "outcome=RefreshAuthAndResubmit; later progress entered auth recovery; {}",
                    server.request_log_summary()
                ),
                Ok(SamplerTurnOutcome::RetryTransient { .. }) => panic!(
                    "outcome=RetryTransient; later progress entered transient retry; {}",
                    server.request_log_summary()
                ),
                Err(error) => panic!(
                    "outcome=Err; later progress failed: {error}; {}",
                    server.request_log_summary()
                ),
            }
            assert!(!actor.route_overflow_recovery_armed());
            actor.chat_state_handle.record_token_usage(230_000);
            assert!(
                actor.check_auto_compact_needed().await.is_some(),
                "later goal growth must be allowed to compact again"
            );
            actor.chat_state_handle.record_token_usage(99_741);
            let final_bodies: Vec<_> = server
                .request_bodies()
                .into_iter()
                .filter(|body| body.get("model").is_some())
                .collect();
            assert_eq!(final_bodies.len(), 4, "one later successful provider request");
            assert!(
                final_bodies
                    .iter()
                    .all(|body| body.get("model").and_then(|model| model.as_str()) == Some("test")),
                "all recovery requests must retain the selected model pin; {}",
                server.request_log_summary()
            );
            assert_eq!(
                server
                    .requests()
                    .into_iter()
                    .filter(|entry| entry.path.contains("/v1/responses"))
                    .count(),
                4,
                "all four scripted provider calls must use /v1/responses"
            );
            let before_later_growth = final_bodies.len();
            let mut later_growth_request = actor
                .chat_state_handle
                .build_request(
                    Vec::new(),
                    None,
                    false,
                    None,
                    actor.session_id_string(),
                    "later-growth-preflight".to_owned(),
                )
                .await
                .expect("later growth request");
            // This is the original explicit 99741 + 32768 request. The
            // route catalogue ceiling is not a request pin, but this fixture
            // intentionally keeps the caller's explicit output budget.
            later_growth_request.max_output_tokens = Some(32_768);
            let unlearned_route = actor.reconstruct_full_config().await;
            assert!(
                actor
                    .route_request_overflow_trigger(&later_growth_request, Some(&unlearned_route))
                    .await
                    .is_none(),
                "the later-growth request must fit the original 262K route without learned cap"
            );
            let learned_route = actor
                .route_with_observed_context_cap(Some(&unlearned_route), Some("test"))
                .expect("the learned serving cap remains bound to the selected route");
            assert_eq!(learned_route.context_window, 131_072);
            assert!(
                actor
                    .route_request_overflow_trigger(&later_growth_request, Some(&learned_route))
                    .await
                    .is_some(),
                "the explicit 32768 output pin must retain the original 99741/131072 overflow"
            );
            server.enqueue_response(
                "/v1/responses",
                ScriptedResponse::sse(responses_api_script_exact(&summary, "test")),
            );
            let later_growth_result = actor
                .run_turn_via_sampler(
                    later_growth_request,
                    &mut budget,
                    transient_state(0, true),
                    false,
                    TurnParkState::Fresh,
                )
                .await;
            assert!(
                matches!(
                    later_growth_result,
                    Ok(SamplerTurnOutcome::CompactAndResubmit)
                ),
                "learned serving cap must compact later growth before another provider overflow; {}",
                server.request_log_summary()
            );
            let after_later_growth = server
                .request_bodies()
                .into_iter()
                .filter(|body| body.get("model").is_some())
                .count();
            assert_eq!(
                after_later_growth,
                before_later_growth + 1,
                "later growth should add only the preflight compaction request"
            );
            crate::jev::clear_test_decision_answers();
            crate::jev::clear_test_local_config();
            });
        })
        .expect("spawn large-stack test thread")
        .join()
        .expect("test thread");
}

#[tokio::test(flavor = "current_thread")]
async fn route_overflow_latch_resets_after_real_progress_for_later_goal_growth() {
    use super::super::support::create_test_actor;
    use std::sync::atomic::Ordering;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let actor = create_test_actor(180_000, 200_000, 85, gateway_tx, persistence_tx).await;
            assert!(actor.check_auto_compact_needed().await.is_some());

            actor.arm_route_overflow_recovery();
            assert!(actor.route_overflow_recovery_armed());
            assert!(actor.check_auto_compact_needed().await.is_none());

            // The dispatch success path clears the same latch; model-visible
            // progress must permit the next long-goal growth to compact again.
            actor.clear_route_overflow_recovery();
            assert!(!actor.route_overflow_recovery_armed());
            assert_eq!(
                actor
                    .compaction
                    .auto_compact_suppressed
                    .load(Ordering::Relaxed),
                crate::session::compaction_config::SUPPRESS_NONE
            );
            assert!(actor.check_auto_compact_needed().await.is_some());

            for preserved in [
                crate::session::compaction_config::SUPPRESS_TURN,
                crate::session::compaction_config::SUPPRESS_AUTH,
                crate::session::compaction_config::SUPPRESS_STICKY,
            ] {
                actor
                    .compaction
                    .auto_compact_suppressed
                    .store(preserved, Ordering::Relaxed);
                actor.clear_route_overflow_recovery();
                assert_eq!(
                    actor
                        .compaction
                        .auto_compact_suppressed
                        .load(Ordering::Relaxed),
                    preserved,
                    "clearing a route episode must preserve suppression state {preserved}"
                );
            }
        })
        .await;
}

#[test]
fn compact_skill_schema_keeps_invocation_and_recovery_without_catalog_rows() {
    use crate::sampling::types::ToolDefinition;

    let definition = ToolDefinition::function(
        "skill",
        Some("<available_skills><skill name=\"old\" /></available_skills>"),
        serde_json::json!({"type": "object"}),
    );
    let compact = compact_skill_tool_definition(definition, Some("skill"));
    let description = compact
        .function
        .description
        .expect("compact skill description");
    assert!(description.contains("AvailableSkills"));
    assert!(description.contains("skill_content"));
    assert!(description.contains("recovery/resource"));
    assert!(!description.contains("<available_skills>"));
}

#[test]
fn seed_cutoff_is_inherited_without_a_per_turn_update() {
    let seed = ToolOverrides {
        x_search: Some(x_cut("2020-01-01")),
        web_search: None,
    };
    assert_eq!(resolve_configured_cutoff(Some(seed.clone()), None), seed);
}

#[test]
fn non_empty_base_cutoff_wins_per_tool_and_an_empty_one_reverts_to_the_seed() {
    let seed = ToolOverrides {
        x_search: Some(x_cut("2020-01-01")),
        web_search: Some(WebSearchOptions {
            allowed_domains: Some(vec!["x.com".into()]),
            excluded_domains: None,
        }),
    };
    let base = ToolOverrides {
        x_search: Some(x_cut("2019-06-01")),
        web_search: Some(WebSearchOptions {
            allowed_domains: Some(vec![]),
            excluded_domains: None,
        }),
    };
    let got = resolve_configured_cutoff(Some(seed.clone()), Some(&base));
    assert_eq!(got.x_search, Some(x_cut("2019-06-01")));
    assert_eq!(got.web_search, seed.web_search);
}

#[test]
fn inherited_cutoff_agrees_with_the_wire_echo_so_the_two_implementations_cannot_drift() {
    use distill_sampling_types::{HostedTool, apply_tool_overrides};
    let web = WebSearchOptions {
        allowed_domains: Some(vec!["x.com".into()]),
        excluded_domains: None,
    };
    let cases = [
        (
            Some(ToolOverrides {
                x_search: Some(x_cut("2020-01-01")),
                web_search: None,
            }),
            None,
        ),
        (
            Some(ToolOverrides {
                x_search: Some(x_cut("2020-01-01")),
                web_search: Some(web.clone()),
            }),
            Some(ToolOverrides {
                x_search: Some(x_cut("2019-06-01")),
                web_search: None,
            }),
        ),
        (
            None,
            Some(ToolOverrides {
                x_search: Some(x_cut("2018-01-01")),
                web_search: Some(web.clone()),
            }),
        ),
    ];
    for (seed, base) in cases {
        let mut tools = vec![
            HostedTool::WebSearch { options: None },
            HostedTool::XSearch { options: None },
        ];
        apply_tool_overrides(&mut tools, seed.as_ref());
        let wire_echo = apply_tool_overrides(&mut tools, base.as_ref());
        let inherited = resolve_configured_cutoff(seed.clone(), base.as_ref());
        assert_eq!(wire_echo, inherited, "seed={seed:?} base={base:?}");
    }
}

#[cfg(test)]
mod subagent_sampling_gate_tests {
    use super::super::super::support::create_test_actor;
    use super::super::acquire_subagent_sampling_permit;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Semaphore;

    #[derive(Default)]
    struct ConcurrencyProbe {
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    impl ConcurrencyProbe {
        fn enter(&self) {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        }
        fn leave(&self) {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn subagent_submits_never_exceed_cap_and_excess_queues() {
        const CAP: usize = 3;
        const TURNS: usize = 12;
        let semaphore = Arc::new(Semaphore::new(CAP));
        let probe = Arc::new(ConcurrencyProbe::default());
        let ran = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..TURNS {
            let gate = Some(semaphore.clone());
            let probe = probe.clone();
            let ran = ran.clone();
            handles.push(tokio::spawn(async move {
                let permit = acquire_subagent_sampling_permit(&gate).await;
                assert!(permit.is_some(), "a subagent turn must receive a permit");
                probe.enter();
                tokio::time::sleep(Duration::from_millis(20)).await;
                probe.leave();
                ran.fetch_add(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        assert_eq!(
            ran.load(Ordering::SeqCst),
            TURNS,
            "every queued turn ran (queued, not errored)"
        );
        assert!(
            probe.max_in_flight.load(Ordering::SeqCst) <= CAP,
            "in-flight subagent submits exceeded the cap: {} > {CAP}",
            probe.max_in_flight.load(Ordering::SeqCst),
        );
    }

    #[tokio::test]
    async fn cancelled_waiter_releases_without_deadlock() {
        let semaphore = Arc::new(Semaphore::new(1));
        let gate = Some(semaphore.clone());
        let held = acquire_subagent_sampling_permit(&gate).await;
        assert!(held.is_some());

        let waiter = tokio::spawn({
            let gate = gate.clone();
            async move {
                let _permit = acquire_subagent_sampling_permit(&gate).await;
                std::future::pending::<()>().await;
            }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            semaphore.available_permits(),
            0,
            "slot stays held while the second turn queues"
        );
        waiter.abort();
        let _ = waiter.await;

        drop(held);
        let next = tokio::time::timeout(
            Duration::from_millis(200),
            acquire_subagent_sampling_permit(&gate),
        )
        .await
        .expect("a permit must be free once the held one is released");
        assert!(next.is_some(), "the cancelled waiter did not leak the slot");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn submit_holds_permit_for_subagent_not_main() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let saturated = Arc::new(Semaphore::new(1));
                let _held = saturated.clone().acquire_owned().await.unwrap();

                let (gw_tx, _gw_rx) = tokio::sync::mpsc::unbounded_channel();
                let (p_tx, _p_rx) = tokio::sync::mpsc::unbounded_channel();
                let mut subagent = create_test_actor(0, 200_000, 80, gw_tx, p_tx).await;
                subagent.sampling_gate = Some(saturated.clone());
                let subagent = Arc::new(subagent);

                let queued = tokio::time::timeout(
                    Duration::from_millis(150),
                    subagent.submit_turn_request(Default::default()),
                )
                .await;
                assert!(
                    queued.is_err(),
                    "a subagent submit must queue behind the drained gate, never reaching the sampler"
                );

                let (gw_tx, _gw_rx) = tokio::sync::mpsc::unbounded_channel();
                let (p_tx, _p_rx) = tokio::sync::mpsc::unbounded_channel();
                let main = create_test_actor(0, 200_000, 80, gw_tx, p_tx).await;
                assert!(main.sampling_gate.is_none());
                let main = Arc::new(main);

                let ran = tokio::time::timeout(
                    Duration::from_millis(150),
                    main.submit_turn_request(Default::default()),
                )
                .await;
                assert!(
                    ran.is_ok(),
                    "the main session must reach the sampler even while the gate is drained"
                );
                assert!(
                    main.turn_stream_drained.lock().is_empty(),
                    "a result with no queued terminal event must release request ownership before returning"
                );
            })
            .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn output_reservation_overflow_lowers_learned_cap_without_compacting() {
    use super::super::support::{create_test_actor, transient_state};
    use super::super::{SamplerFailureRecovery, TurnParkState};
    use super::{sampler_route_attribution_endpoint, sampler_route_backend_key};
    use distill_sampler::{SamplerConfig, SamplingErrorInfo, SamplingErrorKind};
    use distill_sampling_types::ConversationRequest;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use tokio::task::LocalSet;

    LocalSet::new()
        .run_until(async {
            let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
            let actor = Arc::new(
                create_test_actor(1_000, 1_048_576, 85, gateway_tx, persistence_tx).await,
            );
            let route = SamplerConfig {
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                model: "vendor/big-model".to_owned(),
                context_window: 1_048_576,
                max_completion_tokens: Some(943_718),
                ..Default::default()
            };
            let error = SamplingErrorInfo {
                kind: SamplingErrorKind::Api,
                status_code: Some(400),
                message: "This endpoint's maximum context length is 1048576 tokens. However, you requested about 1049190 tokens (114270 of text input, 3984 of tool input, 930936 in the output).".to_owned(),
                is_retryable: false,
                retry_after_secs: None,
                should_retry: None,
                error_code: None,
                model_metadata: None,
                empty_response_context: None,
                doom_loop_triggers: None,
                doom_loop_aborted_at_chunk: None,
                credential: distill_sampling_types::SentCredential::Unknown,
            };
            let recover = |output_pinned: bool| {
                actor.handle_sampling_failure_for_route(
                    error.clone(),
                    0,
                    transient_state(0, true),
                    false,
                    TurnParkState::Fresh,
                    Some(&route),
                    Some(930_936),
                    output_pinned,
                )
            };

            // A caller-pinned output keeps the existing behavior: no learned cap.
            let _ = recover(true).await;
            assert!(actor.compaction.route_output_caps.borrow().is_empty());

            let compactions = actor.compaction.count.load(Ordering::Relaxed);
            let outcome = recover(false).await;
            assert!(matches!(outcome, Ok(SamplerFailureRecovery::CompactAndResubmit)));
            assert_eq!(actor.compaction.count.load(Ordering::Relaxed), compactions);
            let learned = 930_936 - 614 - 930_936 / 20;
            let endpoint = sampler_route_attribution_endpoint(&route).unwrap();
            let backend = sampler_route_backend_key(&route);
            assert_eq!(
                actor.compaction.route_output_cap(backend, &endpoint, "vendor/big-model"),
                Some(learned)
            );
            assert_eq!(
                actor.compaction.route_output_cap(backend, &endpoint, "other-model"),
                None,
                "another model must not inherit the learned output cap"
            );

            let mut request = ConversationRequest::default();
            actor
                .bound_request_output_to_route(&mut request, None, Some(&route))
                .await;
            assert_eq!(request.max_output_tokens, Some(learned));
        })
        .await;
}

/// A utility `explore` child (E6) is only an optimization: any failed request
/// on its utility round, a timeout or an overloaded server included, goes back
/// to the child's own model, so the child never does worse than without the
/// lever. Any other routed round keeps the narrower rule: only a request the
/// endpoint rejected falls back.
#[test]
fn a_utility_child_falls_back_on_any_failure_other_routes_only_on_rejection() {
    use distill_sampler::{SamplingErrorInfo, SamplingErrorKind};
    let error = |kind: SamplingErrorKind, status_code: Option<u16>| SamplingErrorInfo {
        kind,
        status_code,
        message: "failed".to_owned(),
        is_retryable: true,
        retry_after_secs: None,
        should_retry: None,
        error_code: None,
        model_metadata: None,
        empty_response_context: None,
        doom_loop_triggers: None,
        doom_loop_aborted_at_chunk: None,
        credential: distill_sampling_types::SentCredential::Unknown,
    };
    let rejected = error(SamplingErrorKind::Api, Some(400));
    let overloaded = error(SamplingErrorKind::Api, Some(503));
    let timed_out = error(SamplingErrorKind::IdleTimeout, None);
    let rate_limited = error(SamplingErrorKind::RateLimited, Some(429));
    for failure in [&rejected, &overloaded, &timed_out, &rate_limited] {
        assert!(
            super::local_route_falls_back(failure, true),
            "{:?}",
            failure.kind
        );
    }
    assert!(super::local_route_falls_back(&rejected, false));
    for failure in [&overloaded, &timed_out, &rate_limited] {
        assert!(
            !super::local_route_falls_back(failure, false),
            "{:?}",
            failure.kind
        );
    }
    // The user cancelled or rewound that round: resending it on the child's
    // own model would spend a call nobody wants and may land on the restored turn.
    let revoked = super::revoked_sampling_info();
    assert!(!super::local_route_falls_back(&revoked, true));
    assert!(!super::local_route_falls_back(&revoked, false));
}

/// The pinned serving path has not been probed against any provider, so only a refusal of a
/// request that carried it may drop it: 400, 404 or 422, not authentication, permission, rate
/// limits, an oversized or incompatible history, and never a request that did not carry it.
#[test]
fn only_a_client_refusal_of_a_request_carrying_the_tier_drops_it() {
    use distill_sampler::{ProviderTier, SamplerConfig, SamplingErrorInfo, SamplingErrorKind};
    use distill_sampling_types::ApiBackend;
    let error =
        |kind: SamplingErrorKind, status_code: Option<u16>, message: &str| SamplingErrorInfo {
            kind,
            status_code,
            message: message.to_owned(),
            is_retryable: false,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
            model_metadata: None,
            empty_response_context: None,
            doom_loop_triggers: None,
            doom_loop_aborted_at_chunk: None,
            credential: distill_sampling_types::SentCredential::Unknown,
        };
    let config = |tier, backend| SamplerConfig {
        base_url: "https://api.example.test/v1".to_owned(),
        provider_tier: tier,
        api_backend: backend,
        ..Default::default()
    };
    let fast = config(Some(ProviderTier::Fast), ApiBackend::Responses);
    for status in [400, 404, 422] {
        let refused = error(
            SamplingErrorKind::Api,
            Some(status),
            "unsupported service_tier",
        );
        assert!(super::provider_tier_rejected(&refused, &fast), "{status}");
        assert!(super::provider_tier_rejected(
            &refused,
            &config(Some(ProviderTier::Fast), ApiBackend::Messages)
        ));
        for not_sent in [
            config(None, ApiBackend::Responses),
            config(Some(ProviderTier::Economy), ApiBackend::Messages),
            config(Some(ProviderTier::Fast), ApiBackend::ChatCompletions),
            SamplerConfig {
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                ..fast.clone()
            },
        ] {
            assert!(
                !super::provider_tier_rejected(&refused, &not_sent),
                "{} {:?} {:?}",
                not_sent.base_url,
                not_sent.provider_tier,
                not_sent.api_backend
            );
        }
    }
    // A refusal that names the serving path is one whatever its status: left as a rate limit
    // it would be retried until the turn fails.
    for named in [
        error(
            SamplingErrorKind::RateLimited,
            Some(429),
            "rate_limit_error: Usage credits are required for fast mode.",
        ),
        error(SamplingErrorKind::Api, Some(403), "service_tier priority is not enabled"),
    ] {
        assert!(super::provider_tier_rejected(&named, &fast), "{:?}", named.message);
    }
    assert!(!super::provider_tier_rejected(
        &error(SamplingErrorKind::Auth, Some(401), "no access to fast mode"),
        &fast
    ));
    for other in [
        error(SamplingErrorKind::Auth, Some(401), "unauthorized"),
        error(SamplingErrorKind::Api, Some(403), "forbidden"),
        error(SamplingErrorKind::RateLimited, Some(429), "slow down"),
        error(SamplingErrorKind::Api, Some(500), "server error"),
        error(
            SamplingErrorKind::Api,
            Some(400),
            "maximum context length is 1000 tokens",
        ),
        error(
            SamplingErrorKind::Api,
            Some(400),
            "invalid encrypted_content",
        ),
        error(SamplingErrorKind::Http, None, "connection reset"),
    ] {
        assert!(
            !super::provider_tier_rejected(&other, &fast),
            "{:?} {:?}",
            other.status_code,
            other.message
        );
    }
}

/// A pinned UltraFast session whose endpoint refuses `service_tier` keeps working: the refused
/// request is resent once without the field, the tier is gone for the rest of the session, a
/// policy row records it and the client hears it once.
#[test]
fn a_refused_provider_tier_is_dropped_and_the_request_resent_without_it() {
    use super::super::support::{create_test_actor, drain_persistence, transient_state};
    use super::super::{SamplerTurnOutcome, TurnParkState};
    use distill_sampler::{ProviderTier, RetryPolicy, SamplerActor, SamplerConfig};
    use distill_sampling_types::{ApiBackend, ConversationItem};
    use distill_test_support::sse::responses_api_script_exact;
    use distill_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse};
    use distill_tool_types::ExecutionMode;
    use std::sync::Arc;
    use tokio::task::LocalSet;

    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime");
            LocalSet::new().block_on(&runtime, async {
                let account_home = tempfile::tempdir().expect("test account home");
                let _accounts = crate::accounts::test_home::TestHomeGuard::new(account_home.path());
                crate::jev::set_test_decision_answers([]);
                crate::jev::set_test_local_config(Default::default());

                let server = MockInferenceServer::start_with_models(vec![
                    MockModelEntry::new("test").with_api_backend("responses"),
                ])
                .await
                .expect("mock server");
                server.enqueue_response(
                    "/v1/responses",
                    ScriptedResponse::json(
                        400,
                        serde_json::json!({"error": {
                            "type": "invalid_request_error",
                            "message": "Unsupported value: 'service_tier'",
                        }}),
                    ),
                );
                server.enqueue_response(
                    "/v1/responses",
                    ScriptedResponse::sse(responses_api_script_exact("done", "test")),
                );

                let sampling_cfg = SamplerConfig {
                    api_key: Some("test-key".to_owned()),
                    base_url: server.url(),
                    model: "test".to_owned(),
                    api_backend: ApiBackend::Responses,
                    context_window: 262_144,
                    max_retries: Some(0),
                    idle_timeout_secs: Some(30),
                    ..Default::default()
                };
                let (sampler_event_tx, sampler_event_rx) =
                    tokio::sync::mpsc::unbounded_channel::<distill_sampler::SamplingEvent>();
                let sampler_handle = SamplerActor::spawn(
                    sampling_cfg,
                    RetryPolicy {
                        max_retries: 0,
                        ..Default::default()
                    },
                    sampler_event_tx,
                );
                let (gateway_tx, mut gateway_rx) = tokio::sync::mpsc::unbounded_channel();
                let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel();
                drain_persistence(persistence_rx);
                let mut actor = create_test_actor(0, 262_144, 85, gateway_tx, persistence_tx).await;
                actor.sampler_handle = sampler_handle;
                actor.max_retries = 0;
                let mut config = actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("config");
                config.base_url = server.url();
                config.api_backend = ApiBackend::Responses;
                config.model = "test".to_owned();
                actor.chat_state_handle.update_sampling_config(config);
                actor.chat_state_handle.replace_conversation(vec![
                    ConversationItem::system("system"),
                    ConversationItem::user("fix the parser"),
                ]);
                actor.execution_mode.store(ExecutionMode::Ultrafast);
                crate::extensions::session_ultracode::pin_provider_tier_for_tests(
                    &actor.session_info,
                    ProviderTier::Fast,
                );
                let actor = Arc::new(actor);
                {
                    let drainer = actor.clone();
                    let mut sampler_event_rx = sampler_event_rx;
                    tokio::task::spawn_local(async move {
                        while let Some(event) = sampler_event_rx.recv().await {
                            drainer.handle_sampling_event(event).await;
                        }
                    });
                }

                let session = actor.session_id_string();
                crate::jev::with_session_scope(&session, async {
                    let mut budget = actor.rate_limit_wait_budget(None);
                    let request = || async {
                        actor
                            .chat_state_handle
                            .build_request(
                                Vec::new(),
                                None,
                                false,
                                None,
                                actor.session_id_string(),
                                "tier".to_owned(),
                            )
                            .await
                            .expect("request")
                    };
                    let first = actor
                        .run_turn_via_sampler(
                            request().await,
                            &mut budget,
                            transient_state(0, true),
                            false,
                            TurnParkState::Fresh,
                        )
                        .await;
                    assert!(
                        matches!(first, Ok(SamplerTurnOutcome::CompactAndResubmit)),
                        "the refusal resubmits; {}",
                        server.request_log_summary()
                    );
                    assert_eq!(
                        crate::extensions::session_ultracode::pinned_provider_tier(
                            &actor.session_info
                        ),
                        None,
                        "dropped for the rest of the session"
                    );
                    let second = actor
                        .run_turn_via_sampler(
                            request().await,
                            &mut budget,
                            transient_state(0, true),
                            false,
                            TurnParkState::Fresh,
                        )
                        .await;
                    assert!(
                        matches!(second, Ok(SamplerTurnOutcome::Response(..))),
                        "{}",
                        server.request_log_summary()
                    );
                    let bodies: Vec<_> = server
                        .request_bodies()
                        .into_iter()
                        .filter(|body| body.get("model").is_some())
                        .collect();
                    assert_eq!(bodies.len(), 2, "{}", server.request_log_summary());
                    assert_eq!(bodies[0]["service_tier"], "priority");
                    assert!(bodies[1].get("service_tier").is_none(), "{}", bodies[1]);
                    assert_eq!(bodies[0]["input"], bodies[1]["input"], "the same request");
                })
                .await;
                assert_eq!(
                    crate::session::acp_session::mode_policy::take_policy_rows(&session)
                        .get("ultrafast:provider_tier_rejected"),
                    Some(&1)
                );
                let mut notices = 0;
                while let Ok(message) = gateway_rx.try_recv() {
                    if let distill_acp_lib::AcpClientMessage::ExtNotification(args) = message
                        && args.request.method.as_ref()
                            == crate::extensions::session_ultracode::PROVIDER_TIER_REJECTED_METHOD
                    {
                        notices += 1;
                    }
                }
                assert_eq!(notices, 1, "the client hears it once");
                crate::jev::clear_test_decision_answers();
                crate::jev::clear_test_local_config();
            });
        })
        .expect("spawn large-stack test thread")
        .join()
        .expect("test thread");
}

#[test]
#[serial_test::serial]
fn account_routing_real_turn_fallback_preserves_selected_pair_for_worker() {
    crate::agent::account_routing::tests::isolated(
        "session::acp_session::sampler_turn::tests::account_routing_real_turn_fallback_preserves_selected_pair_for_worker",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
    use super::super::support::{
        create_test_actor, drain_gateway, drain_persistence, transient_state,
    };
    use super::super::{SamplerTurnOutcome, TurnParkState};
    use crate::agent::account_routing::{AccountRoute, tests::NamedAccounts};
    use distill_sampler::{RetryPolicy, SamplerActor};
    use distill_sampling_types::{ApiBackend, ConversationItem, ToolCall, rs};
    use distill_test_support::{
        MockInferenceServer, MockModelEntry, ScriptedResponse,
        sse::{responses_api_script_exact, messages_api_script, chat_completion_script_exact},
    };
    use std::sync::Arc;
    tokio::task::LocalSet::new().run_until(async {
        let server = MockInferenceServer::start_with_models(vec![MockModelEntry::new("gpt-6.1-sol").with_api_backend("responses")]).await.unwrap();
        let mut fixture = NamedAccounts::new(&server.url());
        fixture.add_expired_claude();
        let mut routing = fixture.store.load_routing().unwrap();
        routing.options.iter_mut().find(|option| option.id == "two").unwrap().main_model = "gpt-6.1-sol".into();
        fixture.store.save_routing(&routing).unwrap();
        for _ in 0..2 { server.enqueue_response("/v1/responses", ScriptedResponse::json(429, serde_json::json!({"error":{"message":"rate limit", "code":"rate_limit_exceeded"}}))); }
        server.enqueue_response("/v1/responses", ScriptedResponse::sse(responses_api_script_exact("main success", "gpt-6-luna")));
        let (events, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let sampler = SamplerActor::spawn(fixture.base(), RetryPolicy::default(), events);
        let (gateway, rx) = tokio::sync::mpsc::unbounded_channel(); drain_gateway(rx);
        let (persistence, rx) = tokio::sync::mpsc::unbounded_channel(); drain_persistence(rx);
        let mut actor = create_test_actor(0, 262_144, 85, gateway, persistence).await;
        actor.sampler_handle = sampler;
        for (id, model) in &fixture.models { actor.models_manager.insert_test_entry(id, model.clone()); }
        let initial = crate::agent::account_routing::select_startup_config(&fixture.base(), &fixture.models, false).await.unwrap();
        actor.persist_account_config(&initial).await.unwrap();
        let history = vec![
            ConversationItem::system("system"),
            ConversationItem::user("portable human request"),
            ConversationItem::Reasoning(rs::ReasoningItem {
                id: "foreign-reason-id".into(), summary: vec![], content: None,
                encrypted_content: Some("foreign-secret".into()), status: None,
            }),
            ConversationItem::BackendToolCall(distill_sampling_types::BackendToolCallItem {
                kind: distill_sampling_types::BackendToolKind::WebSearch(rs::WebSearchToolCall {
                    id: "foreign-backend-id".into(), status: rs::WebSearchToolCallStatus::Completed,
                    action: rs::WebSearchToolCallAction::Search(rs::WebSearchActionSearch {
                        query: "portable query".into(), sources: None,
                    }),
                }),
            }),
            ConversationItem::assistant_tool_calls(vec![ToolCall {
                id: "portable_call".into(), name: "read_file".into(), arguments: "{}".into(),
            }]),
            ConversationItem::tool_result("portable_call", "portable tool result"),
            ConversationItem::agent_message("portable agent task"),
        ];
        let assert_portable_wire = |body: &serde_json::Value| {
            let wire = body.to_string();
            for forbidden in ["foreign-secret", "foreign-reason-id", "foreign-backend-id"] {
                assert!(!wire.contains(forbidden), "foreign model state replayed: {forbidden}");
            }
            for retained in ["portable human request", "portable tool result", "portable query", "portable agent task"] {
                assert!(wire.contains(retained), "lost context: {retained}");
            }
            assert_eq!(wire.matches("portable_call").count(), 2, "client tool call/result stay paired");
            assert_eq!(wire.matches(distill_chat_state::compaction_utils::AGENT_MESSAGE_MODEL_LABEL).count(), 1, "agent provenance is projected exactly once");
        };
        actor.chat_state_handle.replace_conversation(history.clone());
        let actor = Arc::new(actor);
        let drainer = actor.clone();
        tokio::task::spawn_local(async move { while let Some(event) = event_rx.recv().await { drainer.handle_sampling_event(event).await; }});
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "account-main".into()).await.unwrap();
        let mut budget = actor.rate_limit_wait_budget(None);
        let result = actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await;
        assert!(matches!(result, Ok(SamplerTurnOutcome::Response(..))), "selected account request must complete");
        let requests: Vec<_> = server.requests().into_iter().filter(|request| request.path == "/v1/responses").collect();
        assert_eq!(requests.len(), 3, "each eligible account tried once");
        for (request, id) in requests.iter().zip(["one", "two", "three"]) {
            assert_eq!(request.authorization.as_deref(), Some(format!("Bearer {id}-token").as_str()));
            assert_eq!(request.header("chatgpt-account-id"), Some(format!("wire-{id}").as_str()));
            assert_eq!(request.header("x-api-key"), None);
            assert_eq!(request.header("x-distill-account-route"), None);
            assert_eq!(request.header("x-distill-codex-account-anchor"), None);
        }
        assert_eq!(requests[0].body.as_ref().unwrap()["model"], "gpt-6.1-sol");
        assert_eq!(requests[1].body.as_ref().unwrap()["model"], "gpt-6.1-sol", "same model with a different account still discards opaque history");
        assert_eq!(requests[2].body.as_ref().unwrap()["model"], "gpt-6-luna");
        assert!(requests[0].body.as_ref().unwrap().to_string().contains("foreign-secret"), "unchanged account, endpoint, model and backend retain opaque history");
        assert_portable_wire(requests[1].body.as_ref().unwrap());
        assert_portable_wire(requests[2].body.as_ref().unwrap());
        let mut selected = actor.reconstruct_full_config().await;
        let mut route = AccountRoute::read(&selected.extra_headers).unwrap().unwrap();
        assert_eq!(route.account_id, "three");
        assert_eq!(route.failed_options, ["one", "two"]);
        assert_eq!(selected.bearer_resolver.as_ref().unwrap().current_bearer().as_deref(), Some("three-token"));
        route.worker = true; route.write(&mut selected).unwrap();
        let worker = crate::agent::account_routing::config_for_route(&fixture.store, &fixture.models, &selected, &route).await.unwrap();
        server.enqueue_response("/v1/responses", ScriptedResponse::sse(responses_api_script_exact("worker success", "gpt-6.1-sol")));
        // The same production turn pipeline now drives a delegated worker on the inherited pair.
        actor.persist_account_config(&worker).await.unwrap();
        // Root-only failure reset keys to the same prompt index here; the route retains the parent operation.
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "account-worker".into()).await.unwrap();
        let result = actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await;
        assert!(matches!(result, Ok(SamplerTurnOutcome::Response(..))), "selected account request must complete");
        let worker = server.requests().into_iter().filter(|request| request.path == "/v1/responses").last().unwrap();
        assert_eq!(worker.authorization.as_deref(), Some("Bearer three-token"));
        assert_eq!(worker.header("chatgpt-account-id"), Some("wire-three"));
        assert_eq!(worker.body.unwrap()["model"], "gpt-6.1-sol");

        // Exercise the actual local wire backends without weakening provider endpoint guards.
        // Auto's fake ChatGPT accounts remain Responses-only; these explicit local configs
        // share the production persist/normalization and sampler submission paths.
        let mut local = actor.reconstruct_full_config().await;
        local.extra_headers.clear();
        local.bearer_resolver = None;
        local.api_key = Some("local-backend-only".into());
        local.api_backend = ApiBackend::Messages;
        actor.chat_state_handle.replace_conversation(history.clone());
        super::super::persist_chat_history_jsonl_sync(&actor.session_info, &history);
        let session_dir = crate::session::persistence::session_dir(&actor.session_info);
        let route_path = session_dir.join("account-route.json");
        let backup = session_dir.join("account-route.saved");
        let saved_history = std::fs::read(session_dir.join("chat_history.jsonl")).unwrap();
        std::fs::rename(&route_path, &backup).unwrap();
        std::fs::create_dir(&route_path).unwrap();
        let rejected = actor.persist_account_config(&local).await;
        std::fs::remove_dir(&route_path).unwrap();
        std::fs::rename(&backup, &route_path).unwrap();
        assert!(rejected.is_err());
        assert_eq!(serde_json::to_value(actor.chat_state_handle.get_conversation().await).unwrap(), serde_json::to_value(&history).unwrap(), "rejected route cannot rewrite live history");
        assert_eq!(std::fs::read(session_dir.join("chat_history.jsonl")).unwrap(), saved_history);

        for (backend, path, response) in [
            (ApiBackend::Messages, "/v1/messages", messages_api_script("messages success", "gpt-6.1-sol", "end_turn")),
            (ApiBackend::ChatCompletions, "/v1/chat/completions", chat_completion_script_exact("chat success", "gpt-6.1-sol")),
        ] {
            local.api_backend = backend;
            actor.chat_state_handle.replace_conversation(history.clone());
            actor.persist_account_config(&local).await.unwrap();
            actor.sampler_handle.update_config(local.clone());
            server.enqueue_response(path, ScriptedResponse::sse(response));
            let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "portable-backend".into()).await.unwrap();
            let result = actor.submit_turn_request_with_route(request, Some(&local)).await;
            assert!(result.is_ok(), "local {path} failed: {:?}", result.err());
            let sent = server.requests().into_iter().filter(|request| request.path == path).last().unwrap();
            assert_portable_wire(sent.body.as_ref().unwrap());
            assert_eq!(sent.authorization.as_deref(), Some("Bearer local-backend-only"));
            assert_eq!(sent.header("chatgpt-account-id"), None);
            assert_eq!(sent.header("x-api-key"), None);
            assert_eq!(sent.header("x-distill-account-route"), None);
            let stored = actor.chat_state_handle.get_conversation().await;
            assert!(!stored.iter().any(|item| matches!(item, ConversationItem::Reasoning(_) | ConversationItem::BackendToolCall(_))));
            assert_eq!(stored.last().unwrap().text_content(), "portable agent task", "raw task provenance must not be prepared twice");
            let persisted: Vec<ConversationItem> = std::fs::read_to_string(session_dir.join("chat_history.jsonl")).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
            assert_eq!(serde_json::to_value(&persisted).unwrap(), serde_json::to_value(&stored).unwrap());
        }

        // A fresh request already exists when HighestRemaining selects the next route.
        // Verify both that request and the following request built from committed history.
        actor.chat_state_handle.replace_conversation(history);
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "portable-ranked".into()).await.unwrap();
        fixture.routing(crate::accounts::AutoStrategy::HighestRemaining, true);
        fixture.quota("two", Some(90.0));
        actor.chat_state_handle.increment_prompt_index();
        server.enqueue_response("/v1/responses", ScriptedResponse::sse(responses_api_script_exact("ranked success", "gpt-6-luna")));
        let result = actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await;
        assert!(result.is_ok(), "ranked route failed: {:?}", result.err());
        let ranked = server.requests().into_iter().filter(|request| request.path == "/v1/responses").last().unwrap();
        assert_eq!(ranked.header("chatgpt-account-id"), Some("wire-two"));
        assert_portable_wire(ranked.body.as_ref().unwrap());
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "portable-following".into()).await.unwrap();
        server.enqueue_response("/v1/responses", ScriptedResponse::sse(responses_api_script_exact("following success", "gpt-6-luna")));
        let result = actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await;
        assert!(result.is_ok(), "following route failed: {:?}", result.err());
        let following = server.requests().into_iter().filter(|request| request.path == "/v1/responses").last().unwrap();
        assert_portable_wire(following.body.as_ref().unwrap());
        assert_eq!(server.requests().into_iter().filter(|request| request.path == "/v1/responses").count(), 6);
    }).await;

        });
        },
    );
}

#[test]
#[serial_test::serial]
fn account_routing_real_turn_exhausted_auth_and_partial_output_fail_closed() {
    crate::agent::account_routing::tests::isolated(
        "session::acp_session::sampler_turn::tests::account_routing_real_turn_exhausted_auth_and_partial_output_fail_closed",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
    use super::super::TurnParkState;
    use super::super::support::{
        create_test_actor, drain_gateway, drain_persistence, transient_state,
    };
    use crate::agent::account_routing::tests::NamedAccounts;
    use distill_sampler::{RetryPolicy, SamplerActor};
    use distill_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse, SseEvent};
    use std::sync::Arc;
    tokio::task::LocalSet::new().run_until(async {
        let server = MockInferenceServer::start_with_models(vec![MockModelEntry::new("gpt-6.1-sol").with_api_backend("responses")]).await.unwrap();
        let fixture = NamedAccounts::new(&server.url());
        let (events, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let sampler = SamplerActor::spawn(fixture.base(), RetryPolicy::default(), events);
        let (gateway, rx) = tokio::sync::mpsc::unbounded_channel(); drain_gateway(rx);
        let (persistence, rx) = tokio::sync::mpsc::unbounded_channel(); drain_persistence(rx);
        let mut actor = create_test_actor(0, 262_144, 85, gateway, persistence).await;
        actor.sampler_handle = sampler;
        for (id, model) in &fixture.models { actor.models_manager.insert_test_entry(id, model.clone()); }
        actor.chat_state_handle.replace_conversation(vec![distill_sampling_types::ConversationItem::system("system"), distill_sampling_types::ConversationItem::user("answer")]);
        let actor = Arc::new(actor);
        let drainer = actor.clone();
        tokio::task::spawn_local(async move { while let Some(event) = event_rx.recv().await { drainer.handle_sampling_event(event).await; }});
        let mut budget = actor.rate_limit_wait_budget(None);
        for _ in 0..3 { server.enqueue_response("/v1/responses", ScriptedResponse::json(429, serde_json::json!({"error":{"message":"rate limit"}}))); }
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "account-exhausted".into()).await.unwrap();
        let err = actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await.err().unwrap();
        assert!(format!("{err:?}").contains("All account routing options"));
        assert_eq!(server.requests().into_iter().filter(|r| r.path == "/v1/responses").count(), 3);
        actor.chat_state_handle.increment_prompt_index();
        server.enqueue_response("/v1/responses", ScriptedResponse::json(401, serde_json::json!({"error":{"message":"unauthorized"}})));
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "account-auth".into()).await.unwrap();
        assert!(actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await.is_err());
        assert_eq!(server.requests().into_iter().filter(|r| r.path == "/v1/responses").count(), 4, "401 never switches account or retries");
        actor.chat_state_handle.increment_prompt_index();
        server.enqueue_response("/v1/responses", ScriptedResponse::sse(vec![
            SseEvent::with_event("response.output_text.delta", serde_json::json!({"type":"response.output_text.delta", "delta":"accepted partial", "output_index":0,"content_index":0}).to_string()),
            SseEvent::with_event("error", serde_json::json!({"type":"error","code":"rate_limit_exceeded","message":"limit after output"}).to_string()),
        ]));
        let request = actor.chat_state_handle.build_request(vec![], None, false, None, actor.session_id_string(), "account-partial".into()).await.unwrap();
        assert!(actor.run_turn_via_sampler(request, &mut budget, transient_state(0, false), false, TurnParkState::Fresh).await.is_err());
        assert_eq!(server.requests().into_iter().filter(|r| r.path == "/v1/responses").count(), 5, "partial stream is never replayed");
    }).await;

        });
        },
    );
}

#[test]
#[serial_test::serial]
fn account_routing_transport_failure_retries_same_account_and_429_fails_over() {
    crate::agent::account_routing::tests::isolated(
        "session::acp_session::sampler_turn::tests::account_routing_transport_failure_retries_same_account_and_429_fails_over",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                use super::super::TurnParkState;
                use super::super::support::{
                    create_test_actor, drain_gateway, drain_persistence, transient_state,
                };
                use crate::agent::account_routing::tests::NamedAccounts;
                use crate::session::acp_session::SamplerTurnOutcome;
                use distill_sampler::{RetryPolicy, SamplerActor};
                use distill_test_support::sse::responses_api_script_exact;
                use distill_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse};
                use std::sync::Arc;
                use std::sync::atomic::{AtomicUsize, Ordering};

                let server = MockInferenceServer::start_with_models(vec![
                    MockModelEntry::new("gpt-6.1-sol").with_api_backend("responses"),
                ])
                .await
                .unwrap();
                // Closes the first connection before any response header, then forwards to the mock.
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let proxy = format!("http://{}/v1", listener.local_addr().unwrap());
                let upstream = server
                    .url()
                    .trim_start_matches("http://")
                    .trim_end_matches("/v1")
                    .to_owned();
                let accepted = Arc::new(AtomicUsize::new(0));
                let counter = accepted.clone();
                tokio::spawn(async move {
                    while let Ok((mut client, _)) = listener.accept().await {
                        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                            continue;
                        }
                        let upstream = upstream.clone();
                        tokio::spawn(async move {
                            let mut mock = tokio::net::TcpStream::connect(upstream).await.unwrap();
                            let _ = tokio::io::copy_bidirectional(&mut client, &mut mock).await;
                        });
                    }
                });
                let fixture = NamedAccounts::new(&proxy);
                let (events, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
                let sampler = SamplerActor::spawn(fixture.base(), RetryPolicy::default(), events);
                let (gateway, rx) = tokio::sync::mpsc::unbounded_channel();
                drain_gateway(rx);
                let (persistence, rx) = tokio::sync::mpsc::unbounded_channel();
                drain_persistence(rx);
                let mut actor = create_test_actor(0, 262_144, 85, gateway, persistence).await;
                actor.sampler_handle = sampler;
                for (id, model) in &fixture.models {
                    actor.models_manager.insert_test_entry(id, model.clone());
                }
                actor.chat_state_handle.replace_conversation(vec![
                    distill_sampling_types::ConversationItem::system("system"),
                    distill_sampling_types::ConversationItem::user("answer"),
                ]);
                let actor = Arc::new(actor);
                let drainer = actor.clone();
                tokio::task::spawn_local(async move {
                    while let Some(event) = event_rx.recv().await {
                        drainer.handle_sampling_event(event).await;
                    }
                });
                let mut budget = actor.rate_limit_wait_budget(None);
                server.enqueue_response(
                    "/v1/responses",
                    ScriptedResponse::sse(responses_api_script_exact("recovered", "gpt-6.1-sol")),
                );
                let accounts = || -> Vec<String> {
                    server
                        .requests()
                        .iter()
                        .filter(|r| r.path == "/v1/responses")
                        .map(|r| {
                            r.header("chatgpt-account-id")
                                .unwrap_or_default()
                                .to_owned()
                        })
                        .collect()
                };

                let request = actor
                    .chat_state_handle
                    .build_request(
                        vec![],
                        None,
                        false,
                        None,
                        actor.session_id_string(),
                        "account-dropped".into(),
                    )
                    .await
                    .unwrap();
                let result = actor
                    .run_turn_via_sampler(
                        request,
                        &mut budget,
                        transient_state(0, true),
                        false,
                        TurnParkState::Fresh,
                    )
                    .await;
                assert!(
                    matches!(result, Ok(SamplerTurnOutcome::Response(..))),
                    "a dropped connection must not end the turn: {:?}",
                    result.err()
                );
                assert_eq!(
                    accepted.load(Ordering::SeqCst),
                    2,
                    "one dropped, one retried"
                );
                assert_eq!(accounts(), ["wire-one"], "a network blip keeps the account");

                actor.chat_state_handle.increment_prompt_index();
                server.enqueue_response(
                    "/v1/responses",
                    ScriptedResponse::json(
                        429,
                        serde_json::json!({"error":{"message":"rate limit"}}),
                    ),
                );
                server.enqueue_response(
                    "/v1/responses",
                    ScriptedResponse::sse(responses_api_script_exact("failed over", "gpt-6-luna")),
                );
                let request = actor
                    .chat_state_handle
                    .build_request(
                        vec![],
                        None,
                        false,
                        None,
                        actor.session_id_string(),
                        "account-limited".into(),
                    )
                    .await
                    .unwrap();
                let started = std::time::Instant::now();
                let result = actor
                    .run_turn_via_sampler(
                        request,
                        &mut budget,
                        transient_state(0, true),
                        false,
                        TurnParkState::Fresh,
                    )
                    .await;
                assert!(
                    result.is_ok(),
                    "quota moves to the next account: {:?}",
                    result.err()
                );
                assert_eq!(
                    accounts()[1..],
                    ["wire-one", "wire-two"],
                    "429 is not retried on the same account"
                );
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(2),
                    "429 fails over without backoff"
                );
            });
        },
    );
}

#[test]
fn account_routing_deepseek_worker_haiku_and_luna_fallbacks() {
    crate::agent::account_routing::tests::isolated(
        "session::acp_session::sampler_turn::tests::account_routing_deepseek_worker_haiku_and_luna_fallbacks",
        || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&rt, exercise_deepseek_worker_fallbacks());
        },
    );
}

async fn exercise_deepseek_worker_fallbacks() {
    use super::super::TurnParkState;
    use super::super::support::{
        create_test_actor, drain_gateway, drain_persistence, transient_state,
    };
    use crate::accounts::Provider;
    use crate::agent::account_routing::{self, AccountRoute, tests::NamedAccounts};
    use distill_sampler::{CollectedSamplingResult, SamplerHandle};
    use distill_sampling_types::{
        ApiBackend, ConversationItem, ConversationRequest, ConversationResponse, SamplingError,
    };
    use std::sync::{Arc, Mutex};

    let mut fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
    let mut deepseek = fixture.models["gpt-6.1-sol"].clone();
    deepseek.info.model = "deepseek-chat".into();
    deepseek.info.base_url = "https://api.deepseek.com/v1".into();
    deepseek.info.api_backend = ApiBackend::ChatCompletions;
    deepseek.api_key = Some("deepseek-only".into());
    fixture.models.insert("custom-deepseek".into(), deepseek);
    let mut haiku = fixture.models["gpt-6.1-sol"].clone();
    haiku.info.model = "claude-haiku-4-5".into();
    haiku.info.base_url = "https://api.anthropic.com".into();
    haiku.info.api_backend = ApiBackend::Messages;
    fixture.models.insert("haiku".into(), haiku);
    fixture
        .store
        .add("claude", Provider::Claude, "Claude")
        .unwrap();
    let path = fixture.store.credential_path("claude").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_vec(&crate::claude_auth::ClaudeAuthStore {
            access_token: "haiku-only".into(),
            refresh_token: String::new(),
            expires_at: chrono::Utc::now() + chrono::Duration::hours(2),
            scopes: vec![],
            account_uuid: Some("haiku-account".into()),
            email: None,
            organization_uuid: None,
        })
        .unwrap(),
    )
    .unwrap();
    let mut routing = fixture.store.load_routing().unwrap();
    routing.options.truncate(2);
    for (option, fallback) in routing.options.iter_mut().zip(["haiku", "gpt-6-luna"]) {
        option.worker_model = Some("custom-deepseek".into());
        option.worker_fallback_model = Some(fallback.into());
    }
    fixture.store.save_routing(&routing).unwrap();
    let main = account_routing::select_startup_config(&fixture.base(), &fixture.models, false)
        .await
        .unwrap();
    let route = AccountRoute::read(&main.extra_headers).unwrap().unwrap();
    assert_eq!(route.account_id, "one");
    assert_eq!(main.model, "gpt-6.1-sol");
    assert_eq!(
        main.bearer_resolver
            .as_ref()
            .unwrap()
            .current_bearer()
            .as_deref(),
        Some("one-token")
    );
    let (primary, id) =
        account_routing::select_worker_config(&fixture.store, &fixture.models, &main, route)
            .await
            .unwrap();
    assert_eq!(id, "custom-deepseek");
    for (first_fallback, success, partial, expected) in [
        ("haiku", "deepseek-chat", false, vec!["deepseek-chat"]),
        (
            "haiku",
            "claude-haiku-4-5",
            false,
            vec!["deepseek-chat", "claude-haiku-4-5"],
        ),
        (
            "gpt-6-luna",
            "gpt-6-luna",
            false,
            vec!["deepseek-chat", "gpt-6-luna"],
        ),
        (
            "haiku",
            "gpt-6-luna",
            false,
            vec!["deepseek-chat", "claude-haiku-4-5", "gpt-6-luna"],
        ),
        ("haiku", "", true, vec!["deepseek-chat"]),
    ] {
        routing.options[0].worker_fallback_model = Some(first_fallback.into());
        fixture.store.save_routing(&routing).unwrap();
        let (gateway, rx) = tokio::sync::mpsc::unbounded_channel();
        drain_gateway(rx);
        let (persistence, rx) = tokio::sync::mpsc::unbounded_channel();
        drain_persistence(rx);
        let mut actor = create_test_actor(0, 262_144, 85, gateway, persistence).await;
        actor.startup_hints.is_subagent = true;
        for (id, model) in &fixture.models {
            actor.models_manager.insert_test_entry(id, model.clone());
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let record = calls.clone();
        actor.sampler_handle = SamplerHandle::scripted(move |config, request| {
            assert_eq!(request.model.as_deref(), Some(config.model.as_str()));
            let active = AccountRoute::read(&config.extra_headers).unwrap().unwrap();
            let bearer = config
                .bearer_resolver
                .as_ref()
                .and_then(|resolver| resolver.current_bearer());
            match config.model.as_str() {
                "deepseek-chat" => {
                    assert_eq!(config.api_key.as_deref(), Some("deepseek-only"));
                    assert_eq!(config.base_url, "https://api.deepseek.com/v1");
                    assert!(bearer.is_none() && active.credential_account().is_none());
                    assert!(!config.extra_headers.contains_key("chatgpt-account-id"));
                }
                "claude-haiku-4-5" => {
                    assert_eq!(active.account_id, "one");
                    assert_eq!(active.credential_account(), Some("claude"));
                    assert!(active.failed_options.is_empty());
                    assert_eq!(bearer.as_deref(), Some("haiku-only"));
                    assert!(
                        config.api_key.is_none()
                            && !config.extra_headers.contains_key("chatgpt-account-id")
                    );
                }
                "gpt-6-luna" => {
                    if first_fallback == "gpt-6-luna" {
                        assert_eq!(active.account_id, "one");
                        assert!(active.failed_options.is_empty());
                        assert_eq!(bearer.as_deref(), Some("one-token"));
                    } else {
                        assert_eq!(active.account_id, "two");
                        assert_eq!(active.failed_options, ["one"]);
                        assert_eq!(bearer.as_deref(), Some("two-token"));
                    }
                    assert!(
                        config.api_key.is_none()
                            && !config.extra_headers.contains_key("anthropic-beta")
                    );
                }
                other => panic!("unexpected worker {other}"),
            }
            record.lock().unwrap().push(config.model.clone());
            let result = if config.model == success {
                Ok((
                    ConversationResponse {
                        items: vec![ConversationItem::assistant("done")],
                        stop_reason: None,
                        usage: None,
                        cost_usd_ticks: None,
                        message_chunks_emitted: 0,
                        doom_loop_signals: vec![],
                        stop_message: None,
                        message_id: None,
                        raw_stop_reason: None,
                        stop_sequence: None,
                    },
                    Default::default(),
                ))
            } else {
                Err(SamplingError::Api {
                    status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                    message: "worker unavailable".into(),
                    retry_after_secs: None,
                    should_retry: None,
                    error_code: None,
                    model_metadata: None,
                })
            };
            CollectedSamplingResult {
                result,
                terminal_event_queued: false,
                output_observed: partial,
                doom_loop_signals: vec![],
                doom_loop_recovery_attempts: vec![],
            }
        });
        let actor = Arc::new(actor);
        actor.persist_account_config(&primary).await.unwrap();
        let request = ConversationRequest::from_items(vec![ConversationItem::user("run once")]);
        let mut budget = actor.rate_limit_wait_budget(None);
        let result = actor
            .run_turn_via_sampler(
                request,
                &mut budget,
                transient_state(0, false),
                false,
                TurnParkState::Fresh,
            )
            .await;
        assert_eq!(result.is_ok(), !partial, "{:?}", result.err());
        assert_eq!(*calls.lock().unwrap(), expected);
        if !partial {
            let restored =
                account_routing::load_session_config(&actor.session_info, &fixture.models)
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(restored.model, success);
            let routes =
                account_routing::routes_for_turn(&fixture.store, &fixture.models, &restored, true)
                    .await
                    .unwrap();
            assert_eq!(
                routes.first().unwrap().model(),
                AccountRoute::read(&restored.extra_headers)
                    .unwrap()
                    .unwrap()
                    .model()
            );
        }
    }
    // Restore a saved primary after its key disappears. Neither the main
    // bearer nor the unrelated global key may be reused for DeepSeek.
    let cwd = tempfile::tempdir().unwrap();
    let info = crate::session::info::Info {
        id: agent_client_protocol::SessionId::new("deepseek-worker"),
        cwd: cwd.path().to_string_lossy().into_owned(),
    };
    account_routing::save_session_config(&info, &primary).unwrap();
    fixture.models.get_mut("custom-deepseek").unwrap().api_key = None;
    let _global = distill_test_support::EnvGuard::set("XAI_API_KEY", "wrong-provider");
    let restored = account_routing::restore_session_config(&info, &main, &fixture.models)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.model, "claude-haiku-4-5");
    assert!(restored.api_key.is_none());
    assert_eq!(
        restored
            .bearer_resolver
            .unwrap()
            .current_bearer()
            .as_deref(),
        Some("haiku-only")
    );
}
