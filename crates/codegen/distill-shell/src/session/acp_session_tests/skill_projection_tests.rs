// Modified for Distill by Samuel Fajreldines, 2026.
//! Actor-level tests for the request-aware skill listing (Jev P6), the
//! per-turn `<skill_relevance>` hint and the turn-start pass (P1 families, B6
//! delegation).
use super::support::*;
use super::*;

const SKILLS: [&str; 10] = [
    "pdf",
    "graphify",
    "seo-audit",
    "blog-write",
    "ads-google",
    "slides",
    "humanizer",
    "market-copy",
    "stand-up",
    "brand",
];

async fn seed_catalog(actor: &SessionActor) {
    let skills = SKILLS
        .iter()
        .map(
            |name| distill_tools::implementations::skills::types::SkillInfo {
                name: name.to_string(),
                description: format!("Does {name} things."),
                path: format!("/skills/{name}/SKILL.md"),
                enabled: true,
                ..Default::default()
            },
        )
        .collect();
    actor
        .tool_bridge_handle()
        .seed_skill_discovery(None, None, skills, None, None, None, Default::default())
        .await;
}

/// A P6 answer that ranks `top` first with probability `p` and sets the
/// three gate nouls (acts, procedure, prose).
fn ranking(top: &str, p: f64, gates: [f64; 3]) -> distill_workspace::jev::JevAnswerSet {
    use distill_workspace::jev::Answer;
    let mut probabilities: std::collections::BTreeMap<String, f64> =
        SKILLS.iter().map(|name| (name.to_string(), 0.0)).collect();
    probabilities.insert(top.to_owned(), p);
    probabilities.insert("none".to_owned(), 1.0 - p);
    let answers = [
        (
            "best_skill".to_owned(),
            Answer::Choice {
                choice: top.to_owned(),
                probabilities,
                confidence: Some(p),
            },
        ),
        ("gate_acts".to_owned(), Answer::Noul { noul: gates[0] }),
        ("gate_procedure".to_owned(), Answer::Noul { noul: gates[1] }),
        ("gate_prose".to_owned(), Answer::Noul { noul: gates[2] }),
    ]
    .into_iter()
    .collect();
    distill_workspace::jev::JevAnswerSet {
        model: "test-decision-model".to_owned(),
        answers,
        usage: Default::default(),
        request_id: None,
        latency_ms: 1,
    }
}

async fn with_actor<F, Fut>(test: F)
where
    F: FnOnce(SessionActor) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            // The test actor is pinned to a mode, where the default shadow pack would put the
            // mode question on the P6 request; these tests script P6 alone (shadow packs have
            // their own tests in `jev_shadow_packs`).
            crate::jev_shadow::set_test_switches(Some(false), None);
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<distill_acp_lib::AcpClientMessage>();
            let (persistence_tx, _) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            seed_catalog(&actor).await;
            test(actor).await;
            crate::jev::clear_test_decision_answers();
            crate::jev::clear_test_flags();
            crate::jev_shadow::set_test_switches(None, None);
        })
        .await;
}

/// The first prompt's prefix is built before the request enters the
/// conversation; the incoming text must still drive the selection, or the
/// full catalog reaches the model on every request of the session.
#[tokio::test(flavor = "current_thread")]
async fn first_prompt_projection_uses_the_incoming_request() {
    with_actor(|actor| async move {
        crate::jev::set_test_decision_answers([Some(ranking("pdf", 0.9, [0.9, 0.9, 0.1]))]);
        let projection = actor
            .jev_model_skill_projection(Some("export the quarterly report as a PDF"))
            .await
            .expect("a projection for a catalog larger than the descriptor limit");
        let envelope = projection.envelope;
        assert!(envelope.contains("/skills/pdf/SKILL.md"), "{envelope}");
        assert!(
            !envelope.contains("/skills/seo-audit/SKILL.md"),
            "{envelope}"
        );
        assert!(envelope.contains("<other_skills"), "{envelope}");
        assert!(
            envelope.contains("seo-audit"),
            "omitted skills stay listed by name"
        );
        assert!(envelope.contains("Full catalog index for recovery"));
    })
    .await;
}

/// The hint names the one skill the ranking trusts, with its path; a request
/// that needs no procedure gets an explicit "none"; a skill the user named is
/// pointed at without asking Jev.
#[tokio::test(flavor = "current_thread")]
async fn relevance_hint_names_the_skill_or_says_none_applies() {
    with_actor(|actor| async move {
        crate::jev::set_test_decision_answers([
            Some(ranking("slides", 0.85, [0.9, 0.9, 0.1])),
            Some(ranking("slides", 0.85, [0.1, 0.1, 0.9])),
        ]);
        let hint = actor
            .jev_skill_relevance_hint("build a deck for the board meeting")
            .await
            .expect("hint");
        assert!(hint.starts_with("<skill_relevance>\n"), "{hint}");
        assert!(
            hint.contains("`slides` (/skills/slides/SKILL.md)"),
            "{hint}"
        );
        let none = actor
            .jev_skill_relevance_hint("explain what a monad is")
            .await
            .expect("hint");
        assert!(
            none.contains("No skill in the catalog appears relevant"),
            "{none}"
        );
        let named = actor
            .jev_skill_relevance_hint("run /graphify on the docs folder")
            .await
            .expect("hint for a named skill");
        assert!(named.contains("The user named: `graphify`"), "{named}");
        assert_eq!(
            crate::jev::test_decision_answers_remaining(),
            0,
            "the named-skill hint must not spend a Jev call"
        );
    })
    .await;
}

/// A subagent's assignment is written by a model: a skill named in it, even
/// as `/name`, is not the user's choice, so the hint comes from the ranking
/// (which never offers a manual-only skill) instead of a forced read.
#[tokio::test(flavor = "current_thread")]
async fn a_subagent_assignment_is_ranked_not_pinned() {
    with_actor(|mut actor| async move {
        actor.startup_hints.is_subagent = true;
        crate::jev::set_test_decision_answers([Some(ranking("graphify", 0.85, [0.9, 0.9, 0.1]))]);
        let hint = actor
            .jev_skill_relevance_hint("Implement DEV-1, then run /graphify on the docs")
            .await
            .expect("hint");
        assert!(!hint.contains("The user named"), "{hint}");
        assert!(
            hint.contains("Relevant to the current request: `graphify`"),
            "{hint}"
        );
        assert_eq!(
            crate::jev::test_decision_answers_remaining(),
            0,
            "Jev ranked it"
        );
    })
    .await;
}

/// "review the graphify output" mentions a skill name as a plain word: it is
/// ranked like any request instead of forcing the skill body into the turn.
#[tokio::test(flavor = "current_thread")]
async fn a_bare_skill_word_goes_to_the_ranking() {
    with_actor(|actor| async move {
        crate::jev::set_test_decision_answers([Some(ranking("graphify", 0.85, [0.1, 0.1, 0.9]))]);
        let hint = actor
            .jev_skill_relevance_hint("review the graphify output and explain it")
            .await
            .expect("hint");
        assert!(!hint.contains("The user named"), "{hint}");
        assert!(
            hint.contains("No skill in the catalog appears relevant"),
            "{hint}"
        );
        assert_eq!(crate::jev::test_decision_answers_remaining(), 0);
    })
    .await;
}

fn discovered_skills(
    count: usize,
) -> Vec<distill_tools::implementations::skills::types::SkillInfo> {
    (0..count)
        .map(
            |index| distill_tools::implementations::skills::types::SkillInfo {
                name: format!("repo-{index:02}"),
                description: format!("Repo workflow {index}."),
                path: format!("/repo/.claude/skills/repo-{index:02}/SKILL.md"),
                enabled: true,
                ..Default::default()
            },
        )
        .collect()
}

fn discovery_text(skills: &[distill_tools::implementations::skills::types::SkillInfo]) -> String {
    let rows: Vec<String> = skills
        .iter()
        .map(|skill| {
            format!(
                "- {}: {}\n  Absolute path: {}",
                skill.name, skill.description, skill.path
            )
        })
        .collect();
    format!(
        "The following skills are available for use:\n\n{}",
        rows.join("\n")
    )
}

/// A Jev answer naming one skill of the delta.
fn delta_ranking(top: &str) -> distill_workspace::jev::JevAnswerSet {
    let mut answers = ranking("pdf", 0.0, [0.9, 0.9, 0.1]);
    answers.answers.insert(
        "best_skill".to_owned(),
        distill_workspace::jev::Answer::Choice {
            choice: top.to_owned(),
            probabilities: [(top.to_owned(), 0.9), ("none".to_owned(), 0.1)]
                .into_iter()
                .collect(),
            confidence: Some(0.9),
        },
    );
    answers
}

/// Entering a repo with many skills mid-session announced all of them in
/// full (~7 KB, resent on every later call). The announcement keeps full
/// descriptors only for what the request needs, names the rest, and points
/// at an archived index of the new skills.
#[tokio::test(flavor = "current_thread")]
async fn a_large_mid_session_discovery_is_narrowed_to_the_request() {
    with_actor(|actor| async move {
        ask_about(&actor, "export the quarterly report as a PDF");
        let delta = discovered_skills(12);
        let text = discovery_text(&delta);
        crate::jev::set_test_decision_answers([Some(delta_ranking("repo-03"))]);
        let narrowed = actor.jev_narrow_skill_announcement(&text, &delta).await;
        assert!(
            narrowed.contains("/repo/.claude/skills/repo-03/SKILL.md"),
            "{narrowed}"
        );
        assert!(
            !narrowed.contains("/repo/.claude/skills/repo-05/SKILL.md"),
            "{narrowed}"
        );
        assert!(narrowed.contains("<other_skills"), "{narrowed}");
        assert!(
            narrowed.contains("repo-05"),
            "omitted skills stay listed by name"
        );
        assert!(
            narrowed.contains("Full catalog index for recovery"),
            "{narrowed}"
        );
        assert!(narrowed.len() < text.len());
    })
    .await;
}

/// A small discovery is kept as rendered without asking anyone, and with no
/// Jev and no utility answer a large one is kept as rendered too.
#[tokio::test(flavor = "current_thread")]
async fn a_discovery_without_a_ranking_keeps_its_announcement() {
    with_actor(|actor| async move {
        // No utility lane: the utility lever is off.
        crate::jev::set_test_flags(distill_workspace::jev::JevFlags {
            e_cheap_compress: false,
            ..distill_workspace::jev::JevFlags::harness_default()
        });
        ask_about(&actor, "export the quarterly report as a PDF");
        let small = discovered_skills(3);
        let small_text = discovery_text(&small);
        crate::jev::set_test_decision_answers([Some(delta_ranking("repo-01"))]);
        assert_eq!(
            actor
                .jev_narrow_skill_announcement(&small_text, &small)
                .await,
            small_text
        );
        assert_eq!(
            crate::jev::test_decision_answers_remaining(),
            1,
            "no Jev call"
        );

        let large = discovered_skills(12);
        let large_text = discovery_text(&large);
        crate::jev::set_test_decision_answers([None]);
        assert_eq!(
            actor
                .jev_narrow_skill_announcement(&large_text, &large)
                .await,
            large_text
        );
    })
    .await;
}

fn tool_def(name: &str) -> ToolDefinition {
    ToolDefinition::function(name, None::<&str>, serde_json::json!({"type": "object"}))
}

fn family_answers(media: f64, schedule: f64) -> distill_workspace::jev::JevAnswerSet {
    use distill_workspace::jev::Answer;
    distill_workspace::jev::JevAnswerSet {
        model: "test-decision-model".to_owned(),
        answers: [
            ("1:family_media".to_owned(), Answer::Noul { noul: media }),
            (
                "1:family_schedule".to_owned(),
                Answer::Noul { noul: schedule },
            ),
        ]
        .into_iter()
        .collect(),
        usage: Default::default(),
        request_id: None,
        latency_ms: 1,
    }
}

/// Media and scheduling tools stay out of a coding request's tools array, are
/// not asked about again for the same request, and join for good once a
/// request needs them.
#[tokio::test(flavor = "current_thread")]
async fn optional_tool_families_join_when_needed_and_never_leave() {
    with_actor(|actor| async move {
        let defs = || {
            [
                "read_file",
                "run_terminal_command",
                "image_gen",
                "scheduler_list",
            ]
            .map(tool_def)
            .to_vec()
        };
        let kept = |defs: &[ToolDefinition]| -> Vec<String> {
            defs.iter().map(|d| d.function.name.clone()).collect()
        };
        actor.chat_state_handle.replace_conversation(vec![
            ConversationItem::system("sys"),
            ConversationItem::user("<user_query>\nfix the parser\n</user_query>"),
        ]);
        crate::jev::set_test_decision_answers([Some(family_answers(0.02, 0.01))]);
        let first = actor.jev_filter_tool_definitions(defs(), false).await;
        assert_eq!(kept(&first), ["read_file", "run_terminal_command"]);
        let again = actor.jev_filter_tool_definitions(defs(), false).await;
        assert_eq!(
            kept(&again),
            kept(&first),
            "same request: same tools, no new ask"
        );
        assert_eq!(crate::jev::test_decision_answers_remaining(), 0);

        actor.chat_state_handle.replace_conversation(vec![
            ConversationItem::system("sys"),
            ConversationItem::user("<user_query>\ndraw an icon for the app\n</user_query>"),
        ]);
        crate::jev::set_test_decision_answers([Some(family_answers(0.95, 0.01))]);
        let icon = actor.jev_filter_tool_definitions(defs(), false).await;
        assert!(
            kept(&icon).contains(&"image_gen".to_owned()),
            "{:?}",
            kept(&icon)
        );

        actor.chat_state_handle.replace_conversation(vec![
            ConversationItem::system("sys"),
            ConversationItem::user("<user_query>\nnow rename the module\n</user_query>"),
        ]);
        crate::jev::set_test_decision_answers([Some(family_answers(0.01, 0.01))]);
        let later = actor.jev_filter_tool_definitions(defs(), false).await;
        assert!(
            kept(&later).contains(&"image_gen".to_owned()),
            "an included family never leaves"
        );
        assert!(!kept(&later).contains(&"scheduler_list".to_owned()));
    })
    .await;
}

/// A subagent works for a request its parent already judged: a family the
/// parent left out is never asked about or offered, even when the child gets
/// no answer at all, while the parent's own families keep today's fail-open
/// path. The child's set is then what its own subagents start from.
#[tokio::test(flavor = "current_thread")]
async fn a_subagent_starts_from_its_parents_tool_families() {
    with_actor(|mut actor| async move {
        // No utility lane: the child's own pass falls back to "keep pending".
        let mut flags = distill_workspace::jev::JevFlags::harness_default();
        flags.e_cheap_compress = false;
        crate::jev::set_test_flags(flags);
        actor.startup_hints.parent_session_id = Some("family-parent".to_owned());
        crate::jev::note_offered_tool_families("family-parent", ["schedule".to_owned()].into());
        ask_about(&actor, "watch the deploy and tell me when it is done");
        crate::jev::set_test_decision_answers([None]);
        let _ = crate::jev::take_test_asked_questions();
        let kept = actor
            .jev_filter_tool_definitions(optional_family_defs(), false)
            .await;
        let kept: Vec<String> = kept.iter().map(|d| d.function.name.clone()).collect();
        assert_eq!(
            kept,
            ["read_file", "run_terminal_command", "scheduler_list"]
        );
        let asked = crate::jev::take_test_asked_questions().concat();
        assert!(
            !asked.iter().any(|id| id.ends_with("family_media")),
            "the parent left media out, so the child never asks: {asked:?}"
        );
        assert_eq!(
            crate::jev::offered_tool_families(actor.session_info.id.0.as_ref()),
            Some(["schedule".to_owned()].into())
        );
    })
    .await;
}

/// On a model that takes mid-conversation tool changes, a family no request
/// needs yet is held back to be declared deferred, not dropped, so the tools
/// array that opens the cached prefix is the same before and after it joins.
/// A family joining after the first request is offered with a tool addition
/// after the human turn instead of a new tools array, and until then a call
/// that names one of its tools gets an error result and never runs.
#[tokio::test(flavor = "current_thread")]
async fn a_family_joining_later_is_offered_by_a_tool_addition_and_never_runs_before() {
    with_actor(|actor| async move {
        let mut config = actor
            .chat_state_handle
            .get_sampling_config()
            .await
            .expect("sampling config");
        config.model = "claude-opus-5-5".to_owned();
        actor.chat_state_handle.update_sampling_config(config);
        let names = |defs: &[ToolDefinition]| -> Vec<String> {
            defs.iter().map(|d| d.function.name.clone()).collect()
        };
        let held_back = |actor: &SessionActor| names(&actor.jev_ledger.borrow().deferred_tools);

        ask_about(&actor, "fix the parser");
        crate::jev::set_test_decision_answers([Some(family_answers(0.02, 0.01))]);
        let first = actor
            .jev_filter_tool_definitions(optional_family_defs(), false)
            .await;
        assert_eq!(names(&first), ["read_file", "run_terminal_command"]);
        assert_eq!(held_back(&actor), ["image_gen", "scheduler_list"]);

        let call = crate::sampling::types::ToolCallResponse {
            id: "call-deferred-1".to_owned(),
            kind: "function".to_owned(),
            function: crate::sampling::types::ToolCallFunction {
                name: "image_gen".to_owned(),
                arguments: "{}".to_owned(),
            },
        };
        let allowed = actor
            .reject_deferred_tool_calls(vec![call])
            .await
            .expect("rejection");
        assert!(allowed.is_empty(), "a deferred tool never runs");
        let conversation = actor.chat_state_handle.get_conversation().await;
        assert!(
            matches!(conversation.last(), Some(ConversationItem::ToolResult(t))
                if t.tool_call_id.as_str() == "call-deferred-1"
                    && t.content.contains("not available")),
            "{conversation:?}"
        );

        actor.chat_state_handle.replace_conversation(vec![
            ConversationItem::system("sys"),
            ConversationItem::user("<user_query>\nfix the parser\n</user_query>"),
            ConversationItem::assistant("Fixed."),
            ConversationItem::user("<user_query>\ndraw an icon for the app\n</user_query>"),
        ]);
        crate::jev::set_test_decision_answers([Some(family_answers(0.95, 0.01))]);
        let icon = actor
            .jev_filter_tool_definitions(optional_family_defs(), false)
            .await;
        assert!(names(&icon).contains(&"image_gen".to_owned()));
        assert_eq!(held_back(&actor), ["scheduler_list"]);
        let conversation = actor.chat_state_handle.get_conversation().await;
        let addition = conversation.last().expect("tool addition");
        assert!(addition.is_tool_addition(), "{conversation:?}");
        assert_eq!(addition.text_content(), "image_gen");
    })
    .await;
}

fn optional_family_defs() -> Vec<ToolDefinition> {
    [
        "read_file",
        "run_terminal_command",
        "image_gen",
        "scheduler_list",
    ]
    .map(tool_def)
    .to_vec()
}

/// Turn-start answers: both optional families dropped, and B6 judging the
/// request multi-step with independent parts at `parallel`.
fn prelude_answers(parallel: f64) -> distill_workspace::jev::JevAnswerSet {
    use distill_workspace::jev::Answer;
    let mut answers = family_answers(0.02, 0.01);
    answers
        .answers
        .insert("2:fits_single_call".to_owned(), Answer::Noul { noul: 0.1 });
    answers.answers.insert(
        "2:needs_parallel".to_owned(),
        Answer::Noul { noul: parallel },
    );
    answers
}

/// Gives the session a worker model (or none), as a primary session gets one.
pub(super) fn set_worker_model(actor: &SessionActor, worker: Option<&str>) {
    let agent = {
        let base = actor.agent.borrow();
        let mut context = base.prompt_context().clone();
        context.worker_model = worker.map(str::to_owned);
        distill_agent::Agent::new(
            base.definition().clone(),
            context,
            base.system_prompt().to_owned(),
            base.tool_bridge().clone(),
            base.reminder_policy().clone(),
            base.compaction_policy().clone(),
            base.hosted_tools().to_vec(),
            base.backend_search_enabled(),
        )
    };
    *actor.agent.borrow_mut() = agent;
}

fn ask_about(actor: &SessionActor, request: &str) {
    actor.chat_state_handle.replace_conversation(vec![
        ConversationItem::system("sys"),
        ConversationItem::user(format!("<user_query>\n{request}\n</user_query>")),
    ]);
}

fn asks_delegation(ids: &[String]) -> bool {
    ids.iter().any(|id| id == "2:fits_single_call") && ids.iter().any(|id| id == "2:needs_parallel")
}

fn b6_decisions(session_id: &str) -> Vec<String> {
    crate::jev::recorded_decisions_for_test(session_id)
        .into_iter()
        .filter(|(lever, _)| lever == "b6_delegation_hint")
        .map(|(_, decision)| decision)
        .collect()
}

async fn delegation_hints(actor: &SessionActor) -> Vec<String> {
    actor
        .chat_state_handle
        .get_conversation()
        .await
        .iter()
        .map(ConversationItem::text_content)
        .filter(|text| text.contains("<delegation_hint>"))
        .collect()
}

/// The B6 pair on the turn-start request: the path `b6_work_shape = false`
/// keeps. The work-shape tests below cover the default.
fn flags_with_b6(on: bool) -> distill_workspace::jev::JevFlags {
    distill_workspace::jev::JevFlags {
        b6_delegation_hint: on,
        b6_work_shape: false,
        ..distill_workspace::jev::JevFlags::harness_default()
    }
}

fn work_shape_answers(
    shape: &[(&str, f64)],
    parallel: f64,
) -> distill_workspace::jev::JevAnswerSet {
    use distill_workspace::jev::Answer;
    let choice = shape
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| (*id).to_owned())
        .unwrap_or_default();
    distill_workspace::jev::JevAnswerSet {
        model: "liquid/d1.2-20261116".to_owned(),
        answers: [
            (
                "work_shape".to_owned(),
                Answer::Choice {
                    choice,
                    probabilities: shape.iter().map(|(id, p)| ((*id).to_owned(), *p)).collect(),
                    confidence: None,
                },
            ),
            ("needs_parallel".to_owned(), Answer::Noul { noul: parallel }),
        ]
        .into(),
        usage: Default::default(),
        latency_ms: 5,
        request_id: None,
    }
}

/// The work shape is asked when the request arrives, for every new request
/// with a worker, even in UltraSave where the tool-family pass never runs.
/// Its hint is in the conversation before the turn's first model request and
/// says what to hand over. A plain one-call request gets none: a subagent
/// would cost more than it saves.
#[tokio::test(flavor = "current_thread")]
async fn the_work_shape_hint_names_what_to_hand_over_and_skips_short_work() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-work-shape", async {
            crate::jev::set_test_flags(distill_workspace::jev::JevFlags::harness_default());
            set_worker_model(&actor, Some("worker-model"));
            actor
                .execution_mode
                .store(distill_tool_types::ExecutionMode::Ultrasave);
            for (request, shape, parallel, hint) in [
                (
                    "rename getUserName to get_user_name in all 14 files",
                    &[("specified_work", 0.8), ("single_action", 0.2)][..],
                    0.1,
                    Some("already specifies"),
                ),
                (
                    "find out why the integration test flakes on CI and fix it",
                    &[
                        ("investigation", 0.7),
                        ("specified_work", 0.2),
                        ("single_action", 0.1),
                    ][..],
                    0.1,
                    Some("found out first"),
                ),
                (
                    "design and implement a plugin system for the CLI",
                    &[
                        ("open_design", 0.6),
                        ("specified_work", 0.3),
                        ("direct_answer", 0.1),
                    ][..],
                    0.7,
                    Some("leaves decisions open"),
                ),
                (
                    "what does ENOENT mean?",
                    &[("direct_answer", 0.9), ("single_action", 0.1)][..],
                    0.0,
                    None,
                ),
            ] {
                ask_about(&actor, request);
                crate::jev::set_test_decision_answers([Some(work_shape_answers(shape, parallel))]);
                actor.jev_start_work_shape(request);
                // The first flush runs before the first model request: the
                // answer is still on its way and the flush waits for it.
                actor.jev_flush_delegation_hint().await;
                actor.jev_flush_delegation_hint().await;
                let hints = delegation_hints(&actor).await;
                match hint {
                    Some(text) => {
                        assert_eq!(hints.len(), 1, "{request}: {hints:?}");
                        assert!(hints[0].contains(text), "{request}: {hints:?}");
                    }
                    None => assert!(hints.is_empty(), "{request}: {hints:?}"),
                }
            }
            let asked = crate::jev::take_test_asked_questions();
            assert_eq!(
                asked.len(),
                4,
                "one work-shape request per human request: {asked:?}"
            );
            assert!(
                asked
                    .iter()
                    .all(|ids| ids == &["needs_parallel", "work_shape"]),
                "{asked:?}"
            );
            assert_eq!(
                b6_decisions("b6-work-shape"),
                ["delegate", "investigate", "settle_then_delegate", "single"]
            );
        })
        .await;
    })
    .await;
}

/// A session that cannot delegate (UltraFast) still gets the work-shape
/// answer: open design brings the element-by-element check, which lifted the
/// Paris, 1888 pages, and nothing else does, since there is no one to hand
/// work to.
#[tokio::test(flavor = "current_thread")]
async fn a_session_that_cannot_delegate_gets_only_the_open_design_check() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-work-shape-solo", async {
            crate::jev::set_test_flags(distill_workspace::jev::JevFlags::harness_default());
            set_worker_model(&actor, Some("worker-model"));
            actor
                .execution_mode
                .store(distill_tool_types::ExecutionMode::Ultrafast);
            for (request, shape, adds_check) in [
                (
                    "design and build a voxel diorama page",
                    &[("open_design", 0.7), ("specified_work", 0.3)][..],
                    true,
                ),
                (
                    "rename getUserName in all 14 files",
                    &[("specified_work", 0.8), ("single_action", 0.2)][..],
                    false,
                ),
            ] {
                ask_about(&actor, request);
                crate::jev::set_test_decision_answers([Some(work_shape_answers(shape, 0.1))]);
                actor.jev_start_work_shape(request);
                actor.jev_flush_delegation_hint().await;
                let conversation = actor.chat_state_handle.get_conversation().await;
                let checks = conversation
                    .iter()
                    .map(ConversationItem::text_content)
                    .filter(|text| {
                        text.contains("<planning_hint>This request leaves decisions open")
                    })
                    .count();
                assert_eq!(checks, usize::from(adds_check), "{request}");
                assert!(
                    delegation_hints(&actor).await.is_empty(),
                    "{request}: no one to delegate to"
                );
            }
        })
        .await;
    })
    .await;
}

/// The first request waits a bounded time for the hint and no longer: an
/// answer that is late leaves the turn alone and joins at a later flush.
#[tokio::test(flavor = "current_thread")]
async fn a_late_work_shape_answer_does_not_hold_the_turn_and_joins_later() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-work-shape-late", async {
            crate::jev::set_test_flags(distill_workspace::jev::JevFlags::harness_default());
            set_worker_model(&actor, Some("worker-model"));
            ask_about(&actor, "rename the module in every file");
            let (send, receive) = tokio::sync::oneshot::channel();
            actor.jev_ledger.borrow_mut().work_shape = Some(super::jev_ledger::WorkShapeAsk {
                turn: actor.current_turn_number.get(),
                // Asked long enough ago that the wait is already spent.
                started: std::time::Instant::now() - std::time::Duration::from_secs(5),
                answer: Some(tokio::task::spawn_local(async move { receive.await.ok() })),
            });
            let before = std::time::Instant::now();
            actor.jev_flush_delegation_hint().await;
            assert!(
                before.elapsed() < std::time::Duration::from_millis(500),
                "no wait left"
            );
            assert!(delegation_hints(&actor).await.is_empty());
            send.send(work_shape_answers(
                &[("specified_work", 0.9), ("single_action", 0.1)],
                0.1,
            ))
            .expect("the ask is still wanted");
            actor.jev_flush_delegation_hint().await;
            assert_eq!(delegation_hints(&actor).await.len(), 1);
        })
        .await;
    })
    .await;
}

/// B6 off asks nothing. A session with nobody to hand work to (no worker, a
/// pinned mode without subagents) is asked too, for the open-design check,
/// and gets no delegation hint. Under Auto the mode is picked after the ask,
/// and a pick without subagents drops a delegation answer.
#[tokio::test(flavor = "current_thread")]
async fn the_work_shape_is_asked_wherever_b6_is_on_and_delegation_needs_someone_to_take_it() {
    use distill_tool_types::{ExecutionMode, V2Modes};
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-work-shape-off", async {
            super::mode_policy::set_v2_modes_for_tests(Some(
                V2Modes::default().with(ExecutionMode::Ultrafast),
            ));
            let request = "rename the module in every file";
            ask_about(&actor, request);
            let on = distill_workspace::jev::JevFlags::harness_default();
            let b6_off = distill_workspace::jev::JevFlags {
                b6_delegation_hint: false,
                ..on
            };
            for (flags, worker, mode, asked) in [
                (on, None, ExecutionMode::Normal, true),
                (b6_off, Some("worker-model"), ExecutionMode::Normal, false),
                (on, Some("worker-model"), ExecutionMode::Ultrafast, true),
            ] {
                crate::jev::set_test_flags(flags);
                set_worker_model(&actor, worker);
                actor.execution_mode.store(mode);
                crate::jev::set_test_decision_answers([Some(work_shape_answers(
                    &[("specified_work", 0.9), ("single_action", 0.1)],
                    0.1,
                ))]);
                actor.jev_start_work_shape(request);
                actor.jev_flush_delegation_hint().await;
                assert_eq!(
                    !crate::jev::take_test_asked_questions().is_empty(),
                    asked,
                    "worker={worker:?} {mode:?}"
                );
                assert!(
                    delegation_hints(&actor).await.is_empty(),
                    "worker={worker:?} {mode:?}"
                );
                crate::jev::clear_test_decision_answers();
            }
            crate::jev::set_test_flags(on);
            set_worker_model(&actor, Some("worker-model"));
            actor.execution_mode.store_auto(ExecutionMode::Ultrafast);
            crate::jev::set_test_decision_answers([Some(work_shape_answers(
                &[("specified_work", 0.9), ("single_action", 0.1)],
                0.1,
            ))]);
            actor.jev_start_work_shape(request);
            actor.jev_flush_delegation_hint().await;
            assert!(
                delegation_hints(&actor).await.is_empty(),
                "Auto picked a mode without subagents"
            );
            super::mode_policy::set_v2_modes_for_tests(None);
        })
        .await;
    })
    .await;
}

/// Shadow mode: with the flag off (the default) B6 still rides on the
/// turn-start request and its answer is recorded, but the prompt is unchanged.
#[tokio::test(flavor = "current_thread")]
async fn jev_b6_is_asked_and_recorded_without_a_hint_while_the_flag_is_off() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-flag-off", async {
            crate::jev::set_test_flags(flags_with_b6(false));
            set_worker_model(&actor, Some("worker-model"));
            ask_about(&actor, "fix the parser and, separately, update the docs");
            crate::jev::set_test_decision_answers([Some(prelude_answers(0.9))]);
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            let asked = crate::jev::take_test_asked_questions();
            assert_eq!(asked.len(), 1, "one turn-start request: {asked:?}");
            assert!(asks_delegation(&asked[0]), "{asked:?}");
            assert_eq!(b6_decisions("b6-flag-off"), ["delegate"]);
            actor.jev_flush_delegation_hint().await;
            assert!(delegation_hints(&actor).await.is_empty());
        })
        .await;
    })
    .await;
}

/// With the flag on, a suggestion reaches the turn once: later rounds and a
/// second pass over the same request add nothing.
#[tokio::test(flavor = "current_thread")]
async fn jev_b6_suggestion_adds_the_hint_exactly_once_with_the_flag_on() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-flag-on", async {
            crate::jev::set_test_flags(flags_with_b6(true));
            set_worker_model(&actor, Some("worker-model"));
            ask_about(&actor, "fix the parser and, separately, update the docs");
            crate::jev::set_test_decision_answers([Some(prelude_answers(0.9))]);
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            actor.jev_flush_delegation_hint().await;
            actor.jev_flush_delegation_hint().await;
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            actor.jev_flush_delegation_hint().await;
            assert_eq!(
                delegation_hints(&actor).await,
                ["<delegation_hint>This request has independent parts: split them into narrow subagent assignments and launch them together in one message.</delegation_hint>"]
            );
            assert_eq!(b6_decisions("b6-flag-on"), ["delegate"]);
        })
        .await;
    })
    .await;
}

/// Multi-step work without independent parts still goes to the cheaper
/// worker: the hint says so in its own words, and one call gets no hint.
#[tokio::test(flavor = "current_thread")]
async fn jev_b6_hints_sequential_multi_step_work_but_not_a_single_call() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-sequential", async {
            crate::jev::set_test_flags(flags_with_b6(true));
            set_worker_model(&actor, Some("worker-model"));
            ask_about(&actor, "build a three.js view of the moon surface");
            crate::jev::set_test_decision_answers([Some(prelude_answers(0.2))]);
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            actor.jev_flush_delegation_hint().await;
            let hints = delegation_hints(&actor).await;
            assert_eq!(hints.len(), 1, "{hints:?}");
            assert!(
                hints[0].contains("hand the reading, editing and command work to a subagent")
                    && !hints[0].contains("independent parts"),
                "{hints:?}"
            );

            ask_about(&actor, "what does this flag do?");
            let mut one_call = prelude_answers(0.2);
            one_call.answers.insert(
                "2:fits_single_call".to_owned(),
                distill_workspace::jev::Answer::Noul { noul: 0.9 },
            );
            crate::jev::set_test_decision_answers([Some(one_call)]);
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            actor.jev_flush_delegation_hint().await;
            assert!(delegation_hints(&actor).await.is_empty());
            assert_eq!(b6_decisions("b6-sequential"), ["delegate", "single"]);
        })
        .await;
    })
    .await;
}

/// The mid-turn reminder only reaches a session that can act on it: one
/// whose prompt names a worker, in a mode that allows subagents, with the
/// lever on. Anywhere else it would tell the model to use a tool it lacks.
#[tokio::test(flavor = "current_thread")]
async fn hands_on_reminder_reaches_only_a_session_that_can_delegate() {
    use distill_tool_types::{ExecutionMode, V2Modes};
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-hands-on", async {
            super::mode_policy::set_v2_modes_for_tests(Some(
                V2Modes::default().with(ExecutionMode::Ultrafast),
            ));
            for (flag, worker, mode, reminded) in [
                (true, Some("worker-model"), ExecutionMode::Normal, true),
                (true, Some("worker-model"), ExecutionMode::Ultracode, true),
                (true, None, ExecutionMode::Normal, false),
                (true, Some("worker-model"), ExecutionMode::Ultrafast, false),
                (false, Some("worker-model"), ExecutionMode::Normal, false),
            ] {
                crate::jev::set_test_flags(flags_with_b6(flag));
                set_worker_model(&actor, worker);
                actor.execution_mode.store(mode);
                ask_about(&actor, "fix the renderer");
                actor.flush_hands_on_reminder();
                assert_eq!(
                    delegation_hints(&actor).await.len(),
                    usize::from(reminded),
                    "flag={flag} worker={worker:?} {mode:?}"
                );
            }
            assert_eq!(
                b6_decisions("b6-hands-on"),
                ["hands_on_reminder", "hands_on_reminder"]
            );
            super::mode_policy::set_v2_modes_for_tests(None);
        })
        .await;
    })
    .await;
}

/// Delegation needs a worker to delegate to: without one the same pass sends
/// no B6 question, even with the flag on.
#[tokio::test(flavor = "current_thread")]
async fn jev_b6_without_a_worker_model_sends_no_delegation_questions() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("b6-no-worker", async {
            crate::jev::set_test_flags(flags_with_b6(true));
            set_worker_model(&actor, Some("worker-model"));
            ask_about(&actor, "fix the parser and, separately, update the docs");
            crate::jev::set_test_decision_answers([Some(prelude_answers(0.9))]);
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            set_worker_model(&actor, None);
            ask_about(&actor, "now rename the module and update its tests");
            crate::jev::set_test_decision_answers([Some(prelude_answers(0.9))]);
            actor
                .jev_filter_tool_definitions(optional_family_defs(), false)
                .await;
            let asked = crate::jev::take_test_asked_questions();
            assert_eq!(asked.len(), 2, "{asked:?}");
            assert!(asks_delegation(&asked[0]), "with a worker: {asked:?}");
            assert!(
                !asked[1].iter().any(|id| id.starts_with("2:")),
                "without a worker: {asked:?}"
            );
            assert_eq!(
                b6_decisions("b6-no-worker"),
                ["delegate"],
                "only the request with a worker"
            );
        })
        .await;
    })
    .await;
}

async fn budget_reminders(actor: &SessionActor) -> usize {
    actor
        .chat_state_handle
        .get_conversation()
        .await
        .iter()
        .filter(|item| {
            item.text_content()
                .contains("Budget reached: stop exploring")
        })
        .count()
}

/// Fresh child: one reminder per turn, by request count or by prompt size.
#[tokio::test(flavor = "current_thread")]
async fn report_budget_reminds_a_long_child_once() {
    for (requests, tokens) in [(30, None), (3, Some(100_001))] {
        with_actor(|mut actor| async move {
            actor.startup_hints.report_budget = true;
            let mut sent = false;
            actor.flush_report_budget(2, Some(99_999), &mut sent).await;
            assert_eq!(budget_reminders(&actor).await, 0);
            actor.flush_report_budget(requests, tokens, &mut sent).await;
            actor
                .flush_report_budget(requests + 1, tokens, &mut sent)
                .await;
            assert_eq!(budget_reminders(&actor).await, 1);
        })
        .await;
    }
}

/// Main sessions and forks never get `report_budget`, so they never see it.
#[tokio::test(flavor = "current_thread")]
async fn report_budget_skips_sessions_that_are_not_fresh_children() {
    with_actor(|actor| async move {
        let mut sent = false;
        actor
            .flush_report_budget(99, Some(500_000), &mut sent)
            .await;
        assert_eq!(budget_reminders(&actor).await, 0);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn ultrafast_keeps_permitted_tools_and_skills_without_selection_calls() {
    with_actor(|actor| async move {
        actor
            .execution_mode
            .store(distill_tool_types::ExecutionMode::Ultrafast);
        seed_catalog(&actor).await;
        ask_about(&actor, "fix the parser");
        let _ = crate::jev::take_test_asked_questions();
        let defs = actor
            .jev_filter_tool_definitions(optional_family_defs(), false)
            .await;
        assert_eq!(
            defs.iter().map(|d| &d.function.name).collect::<Vec<_>>(),
            optional_family_defs()
                .iter()
                .map(|d| &d.function.name)
                .collect::<Vec<_>>()
        );
        assert!(actor.jev_ledger.borrow().deferred_tools.is_empty());
        assert!(
            actor
                .jev_model_skill_projection(Some("fix the parser"))
                .await
                .is_none(),
            "None keeps the full catalog"
        );
        assert_eq!(
            actor.tool_bridge_handle().slash_skills().await.len(),
            SKILLS.len()
        );
        assert!(crate::jev::take_test_asked_questions().is_empty());
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn ultrasave_narrows_descriptors_but_preserves_pins_and_catalog_recovery() {
    with_actor(|actor| async move {
        let mut flags = distill_workspace::jev::JevFlags::harness_default();
        flags.e_cheap_compress = false;
        crate::jev::set_test_flags(flags);
        crate::jev::set_test_decision_answers([None, None, None]);
        let normal = actor
            .jev_model_skill_projection(Some("things"))
            .await
            .unwrap();
        actor
            .execution_mode
            .store(distill_tool_types::ExecutionMode::Ultrasave);
        let saved = actor
            .jev_model_skill_projection(Some("things"))
            .await
            .unwrap();
        assert_eq!(normal.rows.matches("/skills/").count(), 8);
        assert_eq!(saved.rows.matches("/skills/").count(), 4);
        assert!(saved.envelope.len() < normal.envelope.len());
        assert!(saved.envelope.contains("Full catalog index for recovery"));
        assert_eq!(
            actor.tool_bridge_handle().slash_skills().await.len(),
            SKILLS.len()
        );

        actor
            .chat_state_handle
            .replace_conversation(vec![ConversationItem::system(
                "<skill name=\"humanizer\">Required instructions.</skill>",
            )]);
        let pinned = actor
            .jev_model_skill_projection(Some(
                "Use /pdf /graphify /seo-audit /blog-write /ads-google /slides",
            ))
            .await
            .unwrap();
        for name in &SKILLS[..7] {
            assert!(pinned.rows.contains(&format!("/skills/{name}/SKILL.md")));
        }
    })
    .await;
}

/// A skill name the events must never carry.
const SENTINEL_SKILL: &str = "sentinel-skill-9d2e";

fn read_of(path: &str) -> distill_tools::types::output::ToolOutput {
    use distill_tools::types::output::{FileContent, ReadFileOutput, ToolOutput};
    ToolOutput::ReadFile(ReadFileOutput::FileContent(FileContent {
        content: String::new(),
        content_concise: None,
        absolute_path: path.into(),
        offset: None,
        limit: None,
        raw_output: String::new(),
        total_lines: 0,
        extracted_images: Vec::new(),
    }))
}

fn skill_call(name: &str, success: bool) -> distill_tools::types::output::ToolOutput {
    distill_tools::types::output::ToolOutput::Skill(
        distill_tools::implementations::skills::skill::SkillOutput {
            success,
            tool_result: String::new(),
            skill_name: name.to_owned(),
            skill_message: None,
            error: None,
        },
    )
}

/// Whether a skill hint is followed can only be measured against the base
/// rate if the hint and every skill read are facts. A read counts when it is
/// a catalog skill's path or a Skill call; the user's own named skill is not
/// a ranking hint; and the skill name itself never reaches the events.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn ranked_hints_and_skill_reads_are_name_hashed_facts() {
    with_actor(|actor| async move {
        let skills = SKILLS
            .iter()
            .chain([&SENTINEL_SKILL])
            .map(
                |name| distill_tools::implementations::skills::types::SkillInfo {
                    name: name.to_string(),
                    description: format!("Does {name} things."),
                    path: format!("/skills/{name}/SKILL.md"),
                    enabled: true,
                    ..Default::default()
                },
            )
            .collect();
        actor
            .tool_bridge_handle()
            .seed_skill_discovery(None, None, skills, None, None, None, Default::default())
            .await;
        crate::jev::set_test_decision_answers([
            Some(ranking(SENTINEL_SKILL, 0.85, [0.9, 0.9, 0.1])),
            Some(ranking("slides", 0.85, [0.1, 0.1, 0.9])),
        ]);
        let session_id = actor.session_info.id.0.to_string();
        let text = crate::jev::session_events_text_for_test(&session_id, async {
            let hint = actor
                .jev_skill_relevance_hint("build the thing")
                .await
                .expect("hint");
            assert!(hint.contains(SENTINEL_SKILL), "{hint}");
            let none = actor
                .jev_skill_relevance_hint("explain what a monad is")
                .await
                .expect("hint");
            assert!(none.contains("No skill"), "{none}");
            let named = actor
                .jev_skill_relevance_hint("run /graphify on the docs folder")
                .await
                .expect("hint");
            assert!(named.contains("The user named"), "{named}");
            let path = format!("/skills/{SENTINEL_SKILL}/SKILL.md");
            actor
                .note_tool_outcome_facts("read_file", &read_of(&path))
                .await;
            actor
                .note_tool_outcome_facts("read_file", &read_of("/docs/notes/SKILL.md"))
                .await;
            actor
                .note_tool_outcome_facts("read_file", &read_of("/repo/src/main.rs"))
                .await;
            actor
                .note_tool_outcome_facts("skill", &skill_call("pdf", true))
                .await;
            actor
                .note_tool_outcome_facts("skill", &skill_call("brand", false))
                .await;
        })
        .await;
        let facts = |kind: &str| -> Vec<serde_json::Value> {
            text.lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|event| event["type"] == kind)
                .collect()
        };
        let suggested = facts("skill_suggested");
        assert_eq!(suggested.len(), 1, "only the ranked hint: {text}");
        assert_eq!(
            suggested[0]["name_hash"],
            crate::jev::outcome_hash(SENTINEL_SKILL)
        );
        let read: Vec<_> = facts("skill_read")
            .into_iter()
            .map(|event| event["name_hash"].clone())
            .collect();
        assert_eq!(
            read,
            [
                crate::jev::outcome_hash(SENTINEL_SKILL),
                crate::jev::outcome_hash("pdf")
            ],
            "the catalog path and the successful Skill call only: {text}"
        );
        // The P6 `jev_decision` line names its options (skill names) by id;
        // the facts themselves never carry the name.
        for line in text
            .lines()
            .filter(|line| !line.contains("\"type\":\"jev_decision\""))
        {
            assert!(!line.contains(SENTINEL_SKILL), "{line}");
        }
    })
    .await;
}

fn flags_with_f1(on: bool) -> distill_workspace::jev::JevFlags {
    distill_workspace::jev::JevFlags {
        f1_followup_label: on,
        ..distill_workspace::jev::JevFlags::harness_default()
    }
}

/// The question ids of the one turn-start request a pass over `request` sent.
async fn turn_start_ids(actor: &SessionActor, request: &str, followup: f64) -> Vec<String> {
    use distill_workspace::jev::Answer;
    let mut answers = family_answers(0.02, 0.01);
    answers.answers.insert(
        "3:reports_previous_result_wrong".to_owned(),
        Answer::Noul { noul: followup },
    );
    ask_about(actor, request);
    crate::jev::set_test_decision_answers([Some(answers)]);
    let _ = crate::jev::take_test_asked_questions();
    actor
        .jev_filter_tool_definitions(optional_family_defs(), false)
        .await;
    let mut asked = crate::jev::take_test_asked_questions();
    assert_eq!(asked.len(), 1, "one turn-start request: {asked:?}");
    asked.remove(0)
}

/// With `f1_followup_label` off a message right after a turn sends the
/// turn-start request without the lever's question; with it on (the
/// default), that request also asks whether the message reports the previous
/// result as wrong, and only the label is recorded. A message with no recent
/// turn end is never asked.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn the_followup_question_rides_the_turn_start_request_only_when_on() {
    with_actor(|actor| async move {
        crate::jev::with_session_scope("f1-followup", async {
            crate::jev::set_test_flags(flags_with_f1(false));
            let today = turn_start_ids(&actor, "fix the parser", 0.9).await;
            actor.jev_ledger.borrow_mut().last_request_end = Some(std::time::Instant::now());
            let off = turn_start_ids(&actor, "that is still broken", 0.9).await;
            assert_eq!(off, today, "lever off: the request is unchanged");
            assert!(!off.iter().any(|id| id.starts_with("3:")), "{off:?}");

            crate::jev::set_test_flags(distill_workspace::jev::JevFlags::harness_default());
            let on = turn_start_ids(&actor, "the parser still fails", 0.9).await;
            let expected: Vec<String> = today
                .iter()
                .cloned()
                .chain(["3:reports_previous_result_wrong".to_owned()])
                .collect();
            assert_eq!(on, expected);

            actor.jev_ledger.borrow_mut().last_request_end = None;
            let cold = turn_start_ids(&actor, "now add a feature", 0.9).await;
            assert_eq!(cold, today, "no recent turn end, no question");
            let labels: Vec<String> = crate::jev::recorded_decisions_for_test("f1-followup")
                .into_iter()
                .filter(|(lever, _)| lever == "f1_followup_label")
                .map(|(_, decision)| decision)
                .collect();
            assert_eq!(labels, ["reports_problem"]);
        })
        .await;
    })
    .await;
}
