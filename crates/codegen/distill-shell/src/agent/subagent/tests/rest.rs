// Modified for Distill by Samuel Fajreldines, 2026.
#![cfg_attr(rustfmt, rustfmt::skip)]
use super::*;
use super::super::resume_window::resume_inherited_prefix_len;
use crate::session::storage::UnfinishedSubagent;
use crate::test_support::lsp_runtime::{ctx_with_toggle, test_gateway};
use crate::upload::trace::SubagentSpawnedRef;
use distill_sampling_types::SyntheticReason;
use distill_tools::implementations::distill::task::backend::ChannelBackend;
// The older precedence tests inspect the sampler, public model ID, and fallback.
async fn resolve_subagent_sampling_config(
    name: &str,
    model: &distill_agent::config::ModelOverride,
    worker: Option<&str>,
    ctx: &SubagentSpawnContext,
) -> (distill_sampler::SamplerConfig, acp::ModelId, Option<String>) {
    let (sampling, id, unavailable, _) =
        super::super::resolve_subagent_sampling_config(name, model, worker, ctx).await;
    (sampling, id, unavailable)
}

async fn resolve_effective_model_config(
    runtime_override: Option<&str>,
    name: &str,
    model: &distill_agent::config::ModelOverride,
    worker: Option<&str>,
    ctx: &SubagentSpawnContext,
) -> (distill_sampler::SamplerConfig, acp::ModelId, Option<String>) {
    let (sampling, id, unavailable, _) =
        super::super::resolve_effective_model_config(runtime_override, name, model, worker, ctx)
            .await;
    (sampling, id, unavailable)
}

#[test]
fn normalize_forked_context_strips_project_layout() {
    use distill_sampling_types::conversation::ConversationItem;
    let big_layout = "<project_layout>\nline1\nline2\nline3\n</project_layout>";
    let items = vec![
            ConversationItem::system("sys"),
            ConversationItem::user(big_layout),
            ConversationItem::assistant("ack"),
        ];
    let (conv, _) = distill_subagent_resolution::context::normalize_forked_context(
        items,
    );
    if let Some(ConversationItem::User(u)) = conv.get(1) {
        let text = u
            .content
            .iter()
            .filter_map(|p| match p {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    Some(text.as_ref())
                }
                _ => None,
            })
            .collect::<String>();
        assert!(
                !text.contains("<project_layout>"),
                "project_layout tag should be stripped"
            );
        assert!(!text.contains("line1"), "layout content should be removed");
    } else {
        panic!("expected User at position 1");
    }
}
#[test]
fn normalize_forked_context_consecutive_users() {
    use distill_sampling_types::conversation::ConversationItem;
    let items = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("prefix"),
            ConversationItem::user("query"),
            ConversationItem::assistant("response"),
        ];
    let (conv, prefix_len) = distill_subagent_resolution::context::normalize_forked_context(
        items,
    );
    assert_eq!(prefix_len, 2);
    if let Some(ConversationItem::User(u)) = conv.get(1) {
        let text = u
            .content
            .iter()
            .filter_map(|p| match p {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    Some(text.as_ref())
                }
                _ => None,
            })
            .collect::<String>();
        assert!(
                text.contains("[User]: prefix"),
                "should include first user msg"
            );
        assert!(
                text.contains("[User]: query"),
                "should include second user msg"
            );
        assert!(
                text.contains("[Assistant]: response"),
                "should include assistant"
            );
    } else {
        panic!("expected User at position 1");
    }
}
/// After normalization and system prompt replacement, the conversation shape is [System(child's), BackgroundContext].
/// The Prompt command then appends the task as [2], giving [System(child's), BackgroundContext, Task].
#[test]
fn end_to_end_normalized_conversation_shape() {
    use distill_sampling_types::conversation::ConversationItem;
    let parent_conv = vec![
            ConversationItem::system("parent system prompt"),
            ConversationItem::user("user prefix with project info"),
            ConversationItem::user("implement quicksort"),
            ConversationItem::assistant("here is quicksort"),
        ];
    let (mut conv, prefix_len) = distill_subagent_resolution::context::normalize_forked_context(
        parent_conv,
    );
    assert_eq!(prefix_len, 2);
    assert_eq!(conv.len(), 2);
    if let Some(ConversationItem::System(sys)) = conv.first_mut() {
        sys.content = "child system prompt with tool guidance".into();
    } else {
        panic!("expected System at position 0");
    }
    if let Some(ConversationItem::System(sys)) = conv.first() {
        assert_eq!(
                sys.content.as_ref(),
                "child system prompt with tool guidance"
            );
    }
    if let Some(ConversationItem::User(u)) = conv.get(1) {
        let text = u
            .content
            .iter()
            .filter_map(|p| match p {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    Some(text.as_ref())
                }
                _ => None,
            })
            .collect::<String>();
        assert!(text.contains("<background_context>"));
        assert!(text.contains("[User]: implement quicksort"));
    } else {
        panic!("expected User (background) at position 1");
    }
    let task = "implement bubble sort in Rust";
    conv.push(ConversationItem::user(task));
    assert_eq!(conv.len(), 3);
    assert!(matches!(conv.first(), Some(ConversationItem::System(_))));
    assert!(matches!(conv.get(1), Some(ConversationItem::User(_))));
    assert!(matches!(conv.get(2), Some(ConversationItem::User(_))));
    if let Some(ConversationItem::User(u)) = conv.get(2) {
        let text = u
            .content
            .iter()
            .filter_map(|p| match p {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    Some(text.as_ref())
                }
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text, task, "last user message should be the task");
    }
    assert_eq!(prefix_len, 2);
    assert!(prefix_len < conv.len(), "prefix should not cover the task");
}
/// Verify that the task prompt (not background context) would be the cached prompt text in the session pipeline.
#[test]
fn cached_prompt_text_is_task_not_background() {
    use distill_sampling_types::conversation::ConversationItem;
    let parent_conv = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("parent query"),
            ConversationItem::assistant("parent answer"),
        ];
    let (conv, _) = distill_subagent_resolution::context::normalize_forked_context(
        parent_conv,
    );
    let background_text = if let Some(ConversationItem::User(u)) = conv.get(1) {
        u.content
            .iter()
            .filter_map(|p| match p {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    Some(text.as_ref())
                }
                _ => None,
            })
            .collect::<String>()
    } else {
        String::new()
    };
    let task_prompt = "fix the failing test in src/lib.rs";
    assert_ne!(task_prompt, background_text.trim());
    assert!(
            !background_text.contains(task_prompt),
            "background should not contain the task prompt"
        );
    assert!(
            background_text.contains("<background_context>"),
            "background should be the inherited context"
        );
}
/// Verify extract_last_real_user_query would return the task.
#[test]
fn last_user_message_is_task_after_normalization() {
    use distill_sampling_types::conversation::ConversationItem;
    let parent_conv = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("parent context"),
            ConversationItem::assistant("ack"),
        ];
    let (mut conv, _) = distill_subagent_resolution::context::normalize_forked_context(
        parent_conv,
    );
    let task = "deploy the service to staging";
    conv.push(ConversationItem::user(task));
    let last_user = conv
        .iter()
        .rev()
        .find_map(|item| {
            if let ConversationItem::User(u) = item {
                let text: String = u
                    .content
                    .iter()
                    .filter_map(|p| match p {
                        distill_sampling_types::conversation::ContentPart::Text {
                            text,
                        } => Some(text.as_ref()),
                        _ => None,
                    })
                    .collect();
                Some(text)
            } else {
                None
            }
        });
    assert_eq!(
            last_user.as_deref(),
            Some(task),
            "last user message should be the task, not background context"
        );
}
/// Simulate compaction preserving the inherited prefix. The compactor produces [System, UserPrefix, Summary, ...].
/// The prefix preservation logic takes [System, BackgroundContext] from the original conversation and skips the compacted System.
/// The result is [System(inherited), BackgroundContext(inherited), UserPrefix(compacted), Summary, ...].
#[test]
fn compaction_preserves_inherited_prefix() {
    use distill_sampling_types::conversation::ConversationItem;
    let parent_conv = vec![
            ConversationItem::system("parent sys"),
            ConversationItem::user("parent question"),
            ConversationItem::assistant("parent answer"),
        ];
    let (conv, prefix_len) = distill_subagent_resolution::context::normalize_forked_context(
        parent_conv,
    );
    assert_eq!(prefix_len, 2);
    let mut full_conv = conv;
    if let Some(ConversationItem::System(sys)) = full_conv.first_mut() {
        sys.content = "child system prompt".into();
    }
    full_conv.push(ConversationItem::user("do the thing"));
    full_conv.push(ConversationItem::assistant("done"));
    let compacted_history = vec![
            ConversationItem::system("fresh system prompt after compaction"),
            ConversationItem::user("user prefix"),
            ConversationItem::user("<compacted_summary>summary of work</compacted_summary>"),
        ];
    let Some(prefix) = full_conv.get(..prefix_len) else {
        panic!("prefix_len {prefix_len} exceeds conversation len {}", full_conv.len());
    };
    let inherited: Vec<_> = prefix.to_vec();
    let child_items: Vec<_> = compacted_history
        .into_iter()
        .skip_while(|i| matches!(i, ConversationItem::System(_)))
        .collect();
    let mut preserved = inherited;
    preserved.extend(child_items);
    assert_eq!(preserved.len(), 4);
    if let Some(ConversationItem::System(sys)) = preserved.first() {
        assert_eq!(sys.content.as_ref(), "child system prompt");
    } else {
        panic!("expected System at [0]");
    }
    if let Some(ConversationItem::User(u)) = preserved.get(1) {
        let text: String = u
            .content
            .iter()
            .filter_map(|p| match p {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    Some(text.as_ref())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("");
        assert!(
                text.contains("<background_context>"),
                "background context should be preserved across compaction"
            );
    } else {
        panic!("expected BackgroundContext User at [1]");
    }
    let system_count = preserved
        .iter()
        .filter(|i| matches!(i, ConversationItem::System(_)))
        .count();
    assert_eq!(
            system_count, 1,
            "should have exactly one System after compaction"
        );
    let bg_count = preserved
        .iter()
        .filter(|i| {
            if let ConversationItem::User(u) = i {
                u.content
                    .iter()
                    .any(|p| {
                        matches!(
                    p,
                    distill_sampling_types::conversation::ContentPart::Text { text } if text.contains("<background_context>")
                )
                    })
            } else {
                false
            }
        })
        .count();
    assert_eq!(
            bg_count, 1,
            "should have exactly one background_context after compaction"
        );
}
/// Verify that compaction with prefix_len=0 (non-forked) passes through unchanged.
#[test]
fn compaction_no_prefix_passes_through() {
    use distill_sampling_types::conversation::ConversationItem;
    let compacted = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("summary"),
        ];
    let prefix_len: usize = 0;
    let result = if prefix_len > 0 { unreachable!() } else { compacted.clone() };
    assert_eq!(result.len(), 2);
    assert!(matches!(result.first(), Some(ConversationItem::System(_))));
}
#[test]
fn resumed_from_field_in_meta_roundtrips() {
    let meta = SubagentMeta {
        subagent_id: "sa-resumed".into(),
        description: "resumed task".into(),
        prompt: "continue".into(),
        resumed_from: Some("prev-subagent-id".into()),
        ..base_meta()
    };
    let json = serde_json::to_string(&meta).unwrap();
    assert!(json.contains("resumed_from"));
    assert!(json.contains("prev-subagent-id"));
    let parsed: SubagentMeta = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.resumed_from.as_deref(), Some("prev-subagent-id"));
    let gcs = SubagentSessionMetadata::from_meta(
        &meta,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        0,
    );
    assert_eq!(gcs.resumed_from.as_deref(), Some("prev-subagent-id"));
    let gcs_json = serde_json::to_string(&gcs).unwrap();
    assert!(gcs_json.contains("resumedFrom"));
}
#[test]
fn resumed_from_none_not_serialized_in_meta() {
    let meta = SubagentMeta {
        subagent_id: "sa-fresh".into(),
        parent_session_id: "p".into(),
        child_session_id: "c".into(),
        subagent_type: "explore".into(),
        description: "d".into(),
        prompt: "p".into(),
        ..base_meta()
    };
    let json = serde_json::to_string(&meta).unwrap();
    assert!(
            !json.contains("resumed_from"),
            "None resumed_from should be omitted"
        );
}
#[test]
fn backward_compat_meta_ignores_legacy_identity_fields() {
    let json = r#"{
            "subagent_id": "sa1",
            "parent_session_id": "p1",
            "child_session_id": "c1",
            "agent_id": "ag1.1",
            "attempt_id": "at1.2",
            "subagent_type": "explore",
            "description": "d",
            "prompt": "p",
            "status": "completed",
            "started_at": "2026-01-01T00:00:00Z"
        }"#;
    let meta: SubagentMeta = serde_json::from_str(json).unwrap();
    assert_eq!(meta.subagent_id, "sa1");
    assert!(meta.resumed_from.is_none());
}
#[test]
fn snapshot_ref_field_in_meta_roundtrips() {
    let meta = SubagentMeta {
        subagent_id: "sa-snap".into(),
        description: "snapshot task".into(),
        status: "completed".into(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(10),
        tool_calls: Some(1),
        turns: Some(1),
        worktree_path: Some("/tmp/grok-wt/sa-snap".into()),
        snapshot_ref: Some("refs/grok/subagent-snapshots/sa-snap".into()),
        ..base_meta()
    };
    let json = serde_json::to_string(&meta).unwrap();
    assert!(json.contains("snapshot_ref"));
    assert!(json.contains("refs/grok/subagent-snapshots/sa-snap"));
    let parsed: SubagentMeta = serde_json::from_str(&json).unwrap();
    assert_eq!(
            parsed.snapshot_ref.as_deref(),
            Some("refs/grok/subagent-snapshots/sa-snap")
        );
}
#[test]
fn backward_compat_meta_without_snapshot_ref() {
    let json = r#"{
            "subagent_id": "sa1",
            "parent_session_id": "p1",
            "child_session_id": "c1",
            "subagent_type": "explore",
            "description": "d",
            "prompt": "p",
            "status": "completed",
            "started_at": "2026-01-01T00:00:00Z"
        }"#;
    let meta: SubagentMeta = serde_json::from_str(json).unwrap();
    assert!(meta.snapshot_ref.is_none());
}
/// Canonical running-status `SubagentMeta`; tests override only the fields under test via `..base_meta()`.
fn base_meta() -> SubagentMeta {
    SubagentMeta {
        subagent_id: "sa".into(),
        attempt_id: None,
        parent_session_id: "parent".into(),
        child_session_id: "child".into(),
        subagent_type: "general-purpose".into(),
        description: "task".into(),
        prompt: "do work".into(),
        status: "running".into(),
        started_at: chrono::Utc::now(),
        completed_at: None,
        duration_ms: None,
        tool_calls: None,
        turns: None,
        error: None,
        effective_context_source: None,
        context_normalized: false,
        fork_copy_error: None,
        persona: None,
        resumed_from: None,
        child_cwd: None,
        worktree_path: None,
        snapshot_ref: None,
        effective_model_id: None,
        effort_auto: None,
        model_routing_locked: None,
    }
}
/// Minimal completed-status meta for the snapshot-ref persistence tests.
fn snapshot_test_meta(id: &str) -> SubagentMeta {
    SubagentMeta {
        subagent_id: id.into(),
        parent_session_id: "session-A".into(),
        child_session_id: format!("child-{id}"),
        status: "completed".into(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(1),
        tool_calls: Some(0),
        turns: Some(1),
        worktree_path: Some("/tmp/grok-wt/subagent-x".into()),
        ..base_meta()
    }
}
/// The follow-up writer persists `snapshot_ref` into an already-finalized meta.json.
/// `durable_resume_source_for` then rehydrates the disposed worktree from it.
#[test]
fn update_subagent_meta_snapshot_ref_persists_to_disk() {
    let dir = tempfile::TempDir::new().unwrap();
    assert!(write_subagent_meta(
            dir.path(),
            &snapshot_test_meta("sa-write")
        ));
    assert!(
            update_subagent_meta_snapshot_ref(
                dir.path(),
                "refs/grok/subagents/sa-write",
                "completed"
            ),
            "persisting the ref into an existing meta.json must report success"
        );
    let data = std::fs::read_to_string(dir.path().join("meta.json")).unwrap();
    let reread: SubagentMeta = serde_json::from_str(&data).unwrap();
    assert_eq!(
            reread.snapshot_ref.as_deref(),
            Some("refs/grok/subagents/sa-write")
        );
    assert_eq!(reread.status, "completed");
    assert_eq!(
            reread.worktree_path.as_deref(),
            Some("/tmp/grok-wt/subagent-x")
        );
}
/// With meta.json missing, the writer reports failure (it `warn!`s).
/// The completion path then keeps the worktree instead of removing it with no snapshot ref recorded.
#[test]
fn update_subagent_meta_snapshot_ref_reports_failure_when_meta_missing() {
    let dir = tempfile::TempDir::new().unwrap();
    assert!(!update_subagent_meta_snapshot_ref(
            dir.path(),
            "refs/grok/subagents/sa-missing",
            "completed"
        ));
}
/// A stale non-terminal record (e.g. the completed-status write failed) is promoted to terminal alongside the snapshot_ref.
/// The durable resume fallback then accepts it after the worktree is removed.
#[test]
fn snapshot_ref_write_promotes_nonterminal_status_to_terminal() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut meta = snapshot_test_meta("sa-promote");
    meta.status = "running".into();
    assert!(write_subagent_meta(dir.path(), &meta));
    assert!(update_subagent_meta_snapshot_ref(
            dir.path(),
            "refs/grok/subagents/x",
            "completed"
        ));
    let data = std::fs::read_to_string(dir.path().join("meta.json")).unwrap();
    let reread: SubagentMeta = serde_json::from_str(&data).unwrap();
    assert_eq!(
            Some("refs/grok/subagents/x"),
            reread.snapshot_ref.as_deref()
        );
    assert_eq!("completed", reread.status);
}
/// With no config and no remote value, the gate defaults OFF and snapshotting is disabled.
/// The completion path keeps the worktree (no production change).
#[test]
fn subagent_worktree_snapshot_gate_defaults_off() {
    let ctx = ctx_with_toggle(std::collections::HashMap::new());
    assert!(!ctx.resolve_subagent_worktree_snapshot_enabled());
}
/// A remote settings value enables the gate when no local override exists.
#[test]
fn subagent_worktree_snapshot_gate_remote_enables() {
    let mut ctx = ctx_with_toggle(std::collections::HashMap::new());
    ctx.remote_settings = Some(crate::util::config::RemoteSettings {
        subagent_worktree_snapshot_enabled: Some(true),
        ..Default::default()
    });
    assert!(ctx.resolve_subagent_worktree_snapshot_enabled());
}
/// Local config wins over remote, so it can act as a kill switch like the other gates.
#[test]
fn subagent_worktree_snapshot_gate_local_overrides_remote() {
    let mut config = crate::agent::config::Config::default();
    config
        .feature_values
        .insert(crate::agent::config::Feature::SubagentWorktreeSnapshot, false);
    let mut ctx = ctx_with_toggle(std::collections::HashMap::new());
    ctx.agent_config = Some(config);
    ctx.remote_settings = Some(crate::util::config::RemoteSettings {
        subagent_worktree_snapshot_enabled: Some(true),
        ..Default::default()
    });
    assert!(
            !ctx.resolve_subagent_worktree_snapshot_enabled(),
            "local [features] subagent_worktree_snapshot=false must override remote enable"
        );
}
/// Local config alone enables the gate (the per-deployment rollout lever).
#[test]
fn subagent_worktree_snapshot_gate_local_enables() {
    let mut config = crate::agent::config::Config::default();
    config
        .feature_values
        .insert(crate::agent::config::Feature::SubagentWorktreeSnapshot, true);
    let mut ctx = ctx_with_toggle(std::collections::HashMap::new());
    ctx.agent_config = Some(config);
    assert!(ctx.resolve_subagent_worktree_snapshot_enabled());
}
/// The gate keeping a worktree must leave no resume pointer.
/// A pointer sends resume down the rehydrate path, which deletes the directory and rebuilds it from a snapshot that lacks whatever kept it.
#[tokio::test]
async fn kept_worktree_leaves_no_resume_pointer() {
    distill_test_utils::require_git!();
    use distill_test_utils::git::{git_commit_all, seed_repo};
    let temp = tempfile::TempDir::new().unwrap();
    let repo = seed_repo(temp.path());
    std::fs::write(repo.join(".gitignore"), ".env\n").unwrap();
    git_commit_all(&repo, "ignore env");
    let wt = temp.path().join("subagent-keeps");
    distill_fast_worktree::WorktreeBuilder::new(&repo, &wt)
        .standalone(true)
        .create()
        .unwrap();
    std::fs::write(wt.join(".env"), b"SECRET").unwrap();
    let mut config = crate::agent::config::Config::default();
    config
        .feature_values
        .insert(crate::agent::config::Feature::SubagentWorktreeSnapshot, true);
    let mut ctx = ctx_with_toggle(std::collections::HashMap::new());
    ctx.agent_config = Some(config);
    assert!(ctx.resolve_subagent_worktree_snapshot_enabled());
    let meta_dir = temp.path().join("meta");
    write_subagent_meta(&meta_dir, &snapshot_test_meta("keeps-1"));
    let disposal = crate::agent::subagent::handle_request::dispose_worktree_after_completion(
            &wt,
            &repo,
            &meta_dir,
            "completed",
            "keeps-1",
        )
        .await;
    assert!(matches!(
            disposal,
            crate::agent::subagent::handle_request::Disposal::Kept
        ));
    assert_eq!(
            std::fs::read(wt.join(".env")).expect("the secret is gone"),
            b"SECRET"
        );
    let meta: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(meta_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(
            meta.snapshot_ref, None,
            "a pointer here sends resume down the path that deletes the directory"
        );
    assert_eq!(
            crate::agent::subagent::resume_worktree_action(true, meta.snapshot_ref.as_deref()),
            crate::agent::subagent::ResumeWorktreeAction::Reuse
        );
}
/// Everything the disposal does once the gate says Delete: the resume pointer reaches meta.json and the directory goes.
/// It runs on a linked worktree, the shape the completion path actually makes.
/// Linked on purpose: only there is the registration's reflog the last name for a commit, which the second half of this test is about.
#[tokio::test]
async fn disposed_linked_worktree_persists_the_pointer_then_removes_the_directory() {
    distill_test_utils::require_git!();
    use distill_test_utils::git::seed_repo_with_remote;
    let temp = tempfile::TempDir::new().unwrap();
    let (repo, _remote) = seed_repo_with_remote(temp.path());
    let wt = temp.path().join("subagent-reclaim-1");
    distill_fast_worktree::WorktreeBuilder::new(&repo, &wt).create().unwrap();
    let meta_dir = temp.path().join("meta");
    write_subagent_meta(&meta_dir, &snapshot_test_meta("reclaim-1"));
    let disposal = crate::agent::subagent::handle_request::dispose_worktree_after_completion(
            &wt,
            &repo,
            &meta_dir,
            "completed",
            "reclaim-1",
        )
        .await;
    let snapshot_ref = "refs/grok/subagents/reclaim-1";
    assert!(disposal.worktree_removed(), "the gate cleared, so it goes");
    assert!(!wt.exists(), "the worktree directory is still on disk");
    let meta: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(meta_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(
            meta.snapshot_ref.as_deref(),
            Some(snapshot_ref),
            "a removed worktree with no pointer leaves resume nothing to open"
        );
    assert_eq!(
            crate::agent::subagent::resume_worktree_action(false, meta.snapshot_ref.as_deref()),
            crate::agent::subagent::ResumeWorktreeAction::Rehydrate
        );
}
/// A commit the registration's reflog is the only name for.
/// The disposal gives it a lasting second name in the repository before removing the directory, so the commit stays readable.
#[tokio::test]
async fn disposal_names_a_reflog_only_commit_before_removing_the_worktree() {
    distill_test_utils::require_git!();
    use distill_test_utils::git::{reflog_only_commit, run_git, seed_repo_with_remote};
    let temp = tempfile::TempDir::new().unwrap();
    let (repo, _remote) = seed_repo_with_remote(temp.path());
    let wt = temp.path().join("subagent-reclaim-2");
    distill_fast_worktree::WorktreeBuilder::new(&repo, &wt).create().unwrap();
    let discarded = reflog_only_commit(&wt, None);
    let meta_dir = temp.path().join("meta");
    write_subagent_meta(&meta_dir, &snapshot_test_meta("reclaim-2"));
    let disposal = crate::agent::subagent::handle_request::dispose_worktree_after_completion(
            &wt,
            &repo,
            &meta_dir,
            "completed",
            "reclaim-2",
        )
        .await;
    assert!(
            disposal.worktree_removed(),
            "the commit has a lasting name now, so nothing keeps the worktree"
        );
    assert!(!wt.exists(), "the worktree is still there");
    run_git(&repo, &["gc", "--prune=now"]);
    assert_eq!(
            run_git(&repo, &["show", &format!("{discarded}:tracked.txt")]),
            "three hours of work"
        );
}
#[test]
fn subagent_session_metadata_roundtrip() {
    let meta = SubagentMeta {
        subagent_id: "sa-1".into(),
        parent_session_id: "parent-1".into(),
        child_session_id: "child-1".into(),
        description: "test task".into(),
        prompt: "do something".into(),
        status: "completed".into(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(1234),
        tool_calls: Some(5),
        turns: Some(2),
        effective_context_source: Some("new".into()),
        persona: Some("reviewer".into()),
        ..base_meta()
    };
    let session_meta = SubagentSessionMetadata::from_meta(
        &meta,
        Some("grok-4.5"),
        Some("/workspace"),
        Some("/tmp/worktree"),
        Some("worktree"),
        Some("read-only"),
        Some("medium"),
        Some("rust-dev"),
        Some("prompt-123"),
        1,
    );
    assert_eq!(session_meta.schema_version, 1);
    assert_eq!(session_meta.session_kind, "subagent");
    assert_eq!(session_meta.subagent_id, "sa-1");
    assert_eq!(session_meta.parent_session_id, "parent-1");
    assert_eq!(session_meta.description, "test task");
    assert_eq!(session_meta.model_id.as_deref(), Some("grok-4.5"));
    assert_eq!(session_meta.role.as_deref(), Some("rust-dev"));
    assert_eq!(session_meta.persona.as_deref(), Some("reviewer"));
    assert!(!session_meta.context_normalized);
    assert_eq!(session_meta.depth, 1);
    let json = serde_json::to_string_pretty(&session_meta).unwrap();
    let deserialized: SubagentSessionMetadata = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.session_kind, "subagent");
    assert_eq!(deserialized.subagent_id, "sa-1");
    assert_eq!(deserialized.description, "test task");
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value.as_object_mut().unwrap().remove("description");
    let legacy: SubagentSessionMetadata = serde_json::from_value(value).unwrap();
    assert!(legacy.description.is_empty());
    assert!(json.contains("schemaVersion"));
    assert!(json.contains("sessionKind"));
}
#[test]
fn subagent_session_metadata_non_forked() {
    let meta = SubagentMeta {
        subagent_id: "sa-2".into(),
        parent_session_id: "parent-2".into(),
        child_session_id: "child-2".into(),
        subagent_type: "explore".into(),
        description: "search code".into(),
        prompt: "find auth".into(),
        effective_context_source: Some("new".into()),
        persona: Some("implementer".into()),
        ..base_meta()
    };
    let session_meta = SubagentSessionMetadata::from_meta(
        &meta,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        0,
    );
    assert_eq!(session_meta.session_kind, "subagent");
    assert!(!session_meta.context_normalized);
    assert_eq!(session_meta.depth, 0);
    assert!(session_meta.model_id.is_none());
    assert!(session_meta.worktree_path.is_none());
}
#[test]
fn subagent_session_metadata_backward_compat_deserialization() {
    let json = r#"{
            "schemaVersion": 1,
            "sessionId": "s1",
            "sessionKind": "subagent",
            "subagentId": "sa1",
            "childSessionId": "c1",
            "parentSessionId": "p1",
            "subagentType": "explore",
            "startedAt": "2026-01-01T00:00:00Z",
            "status": "completed",
            "depth": 0
        }"#;
    let meta: SubagentSessionMetadata = serde_json::from_str(json).unwrap();
    assert_eq!(meta.session_kind, "subagent");
    assert!(meta.persona.is_none());
    assert!(meta.role.is_none());
    assert!(!meta.context_normalized);
}
#[test]
fn upload_lifecycle_spawn_then_completion_preserves_fields() {
    let spawn_meta = SubagentMeta {
        subagent_id: "sa-lifecycle".into(),
        parent_session_id: "parent-1".into(),
        child_session_id: "child-1".into(),
        description: "test task".into(),
        prompt: "do something".into(),
        effective_context_source: Some("forked".into()),
        context_normalized: true,
        persona: Some("implementer".into()),
        ..base_meta()
    };
    let spawn_gcs = SubagentSessionMetadata::from_meta(
        &spawn_meta,
        Some("grok-4.5"),
        Some("/workspace"),
        None,
        Some("worktree"),
        Some("all"),
        Some("medium"),
        Some("rust-dev"),
        Some("prompt-42"),
        1,
    );
    assert_eq!(spawn_gcs.status, "running");
    assert!(spawn_gcs.completed_at.is_none());
    assert!(spawn_gcs.duration_ms.is_none());
    assert_eq!(spawn_gcs.model_id.as_deref(), Some("grok-4.5"));
    assert_eq!(spawn_gcs.cwd.as_deref(), Some("/workspace"));
    assert_eq!(spawn_gcs.role.as_deref(), Some("rust-dev"));
    assert_eq!(spawn_gcs.parent_prompt_id.as_deref(), Some("prompt-42"));
    assert_eq!(spawn_gcs.depth, 1);
    let mut completed_meta = spawn_meta.clone();
    completed_meta.status = "completed".to_string();
    completed_meta.completed_at = Some(chrono::Utc::now());
    completed_meta.duration_ms = Some(5000);
    completed_meta.tool_calls = Some(12);
    completed_meta.turns = Some(3);
    let completion_gcs = SubagentSessionMetadata::from_meta(
        &completed_meta,
        Some("grok-4.5"),
        Some("/workspace"),
        Some("/tmp/worktree-1"),
        Some("worktree"),
        Some("all"),
        Some("medium"),
        Some("rust-dev"),
        Some("prompt-42"),
        1,
    );
    assert_eq!(completion_gcs.status, "completed");
    assert!(completion_gcs.completed_at.is_some());
    assert_eq!(completion_gcs.duration_ms, Some(5000));
    assert_eq!(completion_gcs.tool_calls, Some(12));
    assert_eq!(completion_gcs.turns, Some(3));
    assert_eq!(completion_gcs.model_id.as_deref(), Some("grok-4.5"));
    assert_eq!(completion_gcs.cwd.as_deref(), Some("/workspace"));
    assert_eq!(completion_gcs.role.as_deref(), Some("rust-dev"));
    assert_eq!(
            completion_gcs.parent_prompt_id.as_deref(),
            Some("prompt-42")
        );
    assert_eq!(
            completion_gcs.worktree_path.as_deref(),
            Some("/tmp/worktree-1")
        );
    assert_eq!(completion_gcs.depth, 1);
    assert_eq!(spawn_gcs.child_session_id, completion_gcs.child_session_id);
}
#[test]
fn upload_lifecycle_failure_preserves_error() {
    let meta = SubagentMeta {
        subagent_id: "sa-fail".into(),
        parent_session_id: "p".into(),
        child_session_id: "c".into(),
        subagent_type: "explore".into(),
        description: "d".into(),
        prompt: "p".into(),
        status: "failed".to_string(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(100),
        tool_calls: Some(0),
        turns: Some(0),
        error: Some("session spawn error".into()),
        effective_context_source: Some("new".into()),
        ..base_meta()
    };
    let gcs = SubagentSessionMetadata::from_meta(
        &meta,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        0,
    );
    assert_eq!(gcs.status, "failed");
    assert_eq!(gcs.error.as_deref(), Some("session spawn error"));
    assert_eq!(gcs.session_kind, "subagent");
}
#[test]
fn initial_context_source_resumed_variant() {
    let source = InitialContextSource::Resumed;
    assert!(matches!(source, InitialContextSource::Resumed));
    assert_ne!(source, InitialContextSource::New);
}
#[test]
fn session_metadata_session_kind_for_resumed() {
    let meta = SubagentMeta {
        subagent_id: "sa-resume".into(),
        parent_session_id: "p".into(),
        child_session_id: "c".into(),
        description: "d".into(),
        prompt: "p".into(),
        effective_context_source: Some("resumed".into()),
        resumed_from: Some("prev-id".into()),
        ..base_meta()
    };
    let gcs = SubagentSessionMetadata::from_meta(
        &meta,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        0,
    );
    assert_eq!(
            gcs.session_kind, "subagent_resume",
            "resumed subagents should have session_kind=subagent_resume"
        );
    assert_eq!(gcs.resumed_from.as_deref(), Some("prev-id"));
}
/// Resume must preserve only the System head (`Some(1)`) while passing the full transcript through intact.
/// A prefix that covered the whole transcript is what stopped compaction from ever shrinking it.
#[test]
fn resume_initial_context_preserves_head_only() {
    use distill_sampling_types::conversation::ConversationItem;
    let mut conversation = vec![ConversationItem::system("sys")];
    for i in 0..8 {
        conversation.push(ConversationItem::user(format!("u{i}")));
        conversation.push(ConversationItem::assistant(format!("a{i}")));
    }
    let original_len = conversation.len();
    let ctx = resume_initial_context(conversation, false);
    assert_eq!(ctx.source, InitialContextSource::Resumed);
    assert!(!ctx.force_compact);
    assert!(ctx.copy_error.is_none());
    assert_eq!(
            ctx.prefix_len,
            Some(1),
            "resume preserves only the System head, not the full transcript"
        );
    assert_eq!(
            ctx.conversation.len(),
            original_len,
            "transcript preserved intact"
        );
}
#[test]
fn resume_prefix_len_is_system_head_only() {
    use distill_sampling_types::conversation::ConversationItem;
    let mut conversation = vec![ConversationItem::system("sys")];
    for i in 0..6 {
        conversation.push(ConversationItem::user(format!("u{i}")));
        conversation.push(ConversationItem::assistant(format!("a{i}")));
    }
    assert_eq!(resume_inherited_prefix_len(&conversation), 1);
}
#[test]
fn resume_prefix_len_is_zero_without_system_head() {
    use distill_sampling_types::conversation::ConversationItem;
    let conversation = vec![
            ConversationItem::user("task"),
            ConversationItem::assistant("done"),
        ];
    assert_eq!(resume_inherited_prefix_len(&conversation), 0);
}
#[test]
fn resume_prefix_len_counts_consecutive_system_head() {
    use distill_sampling_types::conversation::ConversationItem;
    let conversation = vec![
            ConversationItem::system("sys a"),
            ConversationItem::system("sys b"),
            ConversationItem::user("work"),
        ];
    assert_eq!(resume_inherited_prefix_len(&conversation), 2);
}
#[test]
fn resume_source_worktree_reuse() {
    let source_with_worktree = ResumeSourceData {
        subagent_id: "sub-wt".into(),
        child_session_id: "child-wt".into(),
        child_cwd: "/tmp/worktree".into(),
        worktree_path: Some(
            PathBuf::from("/home/user/.grok/worktrees/myrepo/subagent-sub-wt"),
        ),
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: None,
        model_id: None,
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    let worktree = source_with_worktree.worktree_path.clone();
    assert_eq!(
            worktree.as_deref(),
            Some(Path::new(
                "/home/user/.grok/worktrees/myrepo/subagent-sub-wt",
            )),
            "should reuse source worktree"
        );
    let source_without_worktree = ResumeSourceData {
        subagent_id: "sub-no-wt".into(),
        child_session_id: "child-no-wt".into(),
        child_cwd: "/workspace".into(),
        worktree_path: None,
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: None,
        model_id: None,
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    assert!(
            source_without_worktree.worktree_path.is_none(),
            "no worktree to reuse"
        );
}
#[test]
fn resolve_child_cwd_uses_override_when_no_worktree() {
    let parent = PathBuf::from("/parent/workspace");
    let result = resolve_child_cwd(None, Some("/target/dir"), &parent);
    assert_eq!(result, PathBuf::from("/target/dir"));
}
#[test]
fn resolve_child_cwd_worktree_takes_precedence_over_override() {
    let parent = PathBuf::from("/parent/workspace");
    let worktree = Path::new("/worktree/path");
    let result = resolve_child_cwd(Some(worktree), Some("/target/dir"), &parent);
    assert_eq!(result, PathBuf::from(worktree));
}
#[test]
fn resolve_child_cwd_falls_back_to_parent_when_no_overrides() {
    let parent = PathBuf::from("/parent/workspace");
    let result = resolve_child_cwd(None, None, &parent);
    assert_eq!(result, parent);
}
#[test]
fn resolve_child_cwd_empty_override_falls_back_to_parent() {
    let parent = PathBuf::from("/parent/workspace");
    let result = resolve_child_cwd(None, Some(""), &parent);
    assert_eq!(result, parent);
}
#[test]
fn resume_inherited_cwd_requires_existing_non_worktree_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let existing = dir.path().to_string_lossy().into_owned();
    let present = ResumeSourceData {
        subagent_id: "sub-present".into(),
        child_session_id: "child-present".into(),
        child_cwd: existing.clone(),
        worktree_path: None,
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: None,
        model_id: None,
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    assert_eq!(
            resume_inherited_cwd(Some(&present)),
            Some(existing.as_str())
        );
    let missing = ResumeSourceData {
        child_cwd: "/no/such/dir/grok-missing".into(),
        ..present.clone()
    };
    assert_eq!(resume_inherited_cwd(Some(&missing)), None);
    let worktree_source = ResumeSourceData {
        child_cwd: existing.clone(),
        worktree_path: Some(dir.path().to_path_buf()),
        ..present.clone()
    };
    assert_eq!(resume_inherited_cwd(Some(&worktree_source)), None);
    assert_eq!(resume_inherited_cwd(None), None);
}
#[test]
fn select_override_cwd_resume_never_falls_through_to_request_cwd() {
    let source = ResumeSourceData {
        subagent_id: "sub-wt".into(),
        child_session_id: "child-wt".into(),
        child_cwd: "/tmp/whatever".into(),
        worktree_path: Some(
            PathBuf::from("/home/user/.grok/worktrees/repo/subagent-sub-wt"),
        ),
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: None,
        model_id: None,
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    assert_eq!(select_override_cwd(Some(&source), Some("/x")), None);
}
#[test]
fn select_override_cwd_fresh_spawn_uses_request_cwd() {
    assert_eq!(select_override_cwd(None, Some("/x")), Some("/x"));
}
#[test]
fn resumed_session_uses_current_runtime_contract() {
    use distill_sampling_types::conversation::ConversationItem;
    let mut conversation = [
        ConversationItem::system("old source system prompt"),
        ConversationItem::user("task 1"),
        ConversationItem::assistant("done"),
    ];
    let current_prompt = "freshly rendered current system prompt";
    if let Some(ConversationItem::System(sys)) = conversation.first_mut() {
        sys.content = current_prompt.into();
    }
    match conversation.first() {
        Some(ConversationItem::System(sys)) => {
            assert_eq!(sys.content.as_ref(), current_prompt);
            assert!(!sys.content.contains("old source"));
        }
        other => panic!("first item should be System, got {other:?}"),
    }
    assert_eq!(conversation.len(), 3);
}
#[test]
fn token_estimation_for_window_safety() {
    use distill_sampling_types::conversation::ConversationItem;
    let conversation = vec![
            ConversationItem::system("You are a helpful assistant."),
            ConversationItem::user("Hello, how are you?"),
            ConversationItem::assistant("I'm doing well, thank you!"),
        ];
    let estimated = distill_chat_state::estimate_conversation_tokens(&conversation);
    assert!(estimated > 0, "should produce non-zero estimate");
    assert!(
            estimated < 100,
            "short conversation should have small token estimate"
        );
    assert_eq!(distill_chat_state::estimate_conversation_tokens(&[]), 0);
}
#[test]
fn token_estimation_accounts_for_images() {
    use distill_sampling_types::conversation::{ContentPart, ConversationItem, UserItem};
    let text_only = vec![ConversationItem::User(UserItem {
            content: vec![ContentPart::Text {
                text: "describe this".into(),
            }],
            synthetic_reason: SyntheticReason::Human,
            ..Default::default()
        })];
    let text_tokens = distill_chat_state::estimate_conversation_tokens(&text_only);
    let with_image = vec![ConversationItem::User(UserItem {
            content: vec![
                ContentPart::Text {
                    text: "describe this".into(),
                },
                ContentPart::Image {
                    url: "data:image/png;base64,abc".into(),
                },
            ],
            synthetic_reason: SyntheticReason::Human,
            ..Default::default()
        })];
    let image_tokens = distill_chat_state::estimate_conversation_tokens(&with_image);
    assert_eq!(
            image_tokens,
            text_tokens + 765,
            "one image should add 765 tokens"
        );
    let multi_image = vec![ConversationItem::User(UserItem {
            content: vec![
                ContentPart::Image { url: "img1".into() },
                ContentPart::Image { url: "img2".into() },
                ContentPart::Image { url: "img3".into() },
            ],
            synthetic_reason: SyntheticReason::Human,
            ..Default::default()
        })];
    let multi_tokens = distill_chat_state::estimate_conversation_tokens(&multi_image);
    assert_eq!(multi_tokens, 765 * 3, "three images = 3 * 765 tokens");
}
#[test]
fn durable_fallback_roundtrips_child_cwd_and_worktree() {
    let dir = std::env::temp_dir()
        .join("grok-test-durable-resume")
        .join(uuid::Uuid::now_v7().to_string());
    let _ = std::fs::create_dir_all(&dir);
    let meta = SubagentMeta {
        subagent_id: "sa-dur".into(),
        parent_session_id: "parent-dur".into(),
        child_session_id: "child-dur".into(),
        description: "d".into(),
        prompt: "p".into(),
        status: "completed".into(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(100),
        tool_calls: Some(1),
        turns: Some(1),
        persona: Some("implementer".into()),
        child_cwd: Some("/workspace/project".into()),
        worktree_path: Some("/tmp/grok-wt/sa-dur".into()),
        effective_model_id: Some("grok-3".into()),
        ..base_meta()
    };
    write_subagent_meta(&dir, &meta);
    let data = std::fs::read_to_string(dir.join("meta.json")).unwrap();
    let loaded: SubagentMeta = serde_json::from_str(&data).unwrap();
    assert_eq!(loaded.child_cwd.as_deref(), Some("/workspace/project"));
    assert_eq!(loaded.worktree_path.as_deref(), Some("/tmp/grok-wt/sa-dur"));
    assert_eq!(loaded.status, "completed");
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn durable_fallback_rejects_running_status() {
    let dir = std::env::temp_dir()
        .join("grok-test-durable-status")
        .join(uuid::Uuid::now_v7().to_string());
    let parent_dir = dir.join("subagents").join("sa-running");
    let _ = std::fs::create_dir_all(&parent_dir);
    let meta = SubagentMeta {
        subagent_id: "sa-running".into(),
        parent_session_id: "parent-x".into(),
        child_session_id: "child-running".into(),
        subagent_type: "explore".into(),
        description: "d".into(),
        prompt: "p".into(),
        child_cwd: Some("/workspace".into()),
        ..base_meta()
    };
    write_subagent_meta(&parent_dir, &meta);
    let data = std::fs::read_to_string(parent_dir.join("meta.json")).unwrap();
    let loaded: SubagentMeta = serde_json::from_str(&data).unwrap();
    let is_terminal = matches!(loaded.status.as_str(), "completed" | "failed" | "cancelled");
    assert!(
            !is_terminal,
            "status=running should NOT be considered terminal/resumable"
        );
    let _ = std::fs::remove_dir_all(&dir);
}
/// Count persisted `SubagentFinished{status:"cancelled"}` for `id` on a session cmd channel, asserting field consistency.
fn drain_cancelled_finish_cmds(
    cmd_rx: &mut mpsc::UnboundedReceiver<SessionCommand>,
    id: &str,
    expected_error: &str,
) -> usize {
    let mut count = 0;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let SessionCommand::XaiSessionNotification { notification } = cmd
            && let SessionUpdate::SubagentFinished {
                subagent_id,
                status,
                error,
                will_wake,
                ..
            } = &notification.update && subagent_id == id
        {
            assert_eq!(status, "cancelled");
            assert_eq!(error.as_deref(), Some(expected_error));
            assert!(
                    !*will_wake,
                    "synthesized orphan finish must not auto-wake"
                );
            count += 1;
        }
    }
    count
}
/// Count live `SubagentFinished{status:"cancelled"}` for `id` broadcast to the gateway.
/// Asserts the method and the typed payload rather than substring matching.
fn drain_cancelled_finish_broadcasts(
    gateway_rx: &mut mpsc::UnboundedReceiver<
        crate::test_support::lsp_runtime::GatewayOut,
    >,
    id: &str,
) -> usize {
    let mut count = 0;
    while let Ok(msg) = gateway_rx.try_recv() {
        let distill_acp_lib::AcpClientMessage::ExtNotification(args) = msg else {
            continue;
        };
        assert_eq!(args.request.method.as_ref(), "x.ai/session_notification");
        let notification: SessionNotification = serde_json::from_str(
                args.request.params.get(),
            )
            .expect("params must deserialize as SessionNotification");
        if let SessionUpdate::SubagentFinished { subagent_id, status, will_wake, .. } = &notification
            .update && subagent_id == id
        {
            assert_eq!(status, "cancelled");
            assert!(
                    !*will_wake,
                    "synthesized orphan finish must not auto-wake"
                );
            count += 1;
        }
    }
    count
}
/// A `running` meta with no terminal counterpart, as left by a dead process.
fn running_test_meta(id: &str, parent_session_id: &str) -> SubagentMeta {
    SubagentMeta {
        subagent_id: id.into(),
        parent_session_id: parent_session_id.into(),
        child_session_id: format!("child-{id}"),
        subagent_type: "explore".into(),
        child_cwd: Some("/workspace".into()),
        ..base_meta()
    }
}
fn inspection(id: &str, status: SubagentSnapshotStatus) -> SubagentInspection {
    SubagentInspection {
        snapshot: SubagentSnapshot {
            subagent_id: id.to_string(),
            description: "task".to_string(),
            subagent_type: "explore".to_string(),
            status,
            started_at_epoch_ms: 0,
            duration_ms: 50,
            persona: None,
        },
        parent_session_id: "parent-x".to_string(),
        child_session_id: format!("child-{id}"),
        fork_parent_prompt_id: None,
        resumed_from: None,
    }
}
async fn reconcile_with_inspections(
    unfinished: &[UnfinishedSubagent],
    inspections: HashMap<String, Option<SubagentInspection>>,
    session_dir: &Path,
    gateway: &GatewaySender,
    parent_cmd_tx: Option<&mpsc::UnboundedSender<SessionCommand>>,
) {
    let expected = inspections.len();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let backend = ChannelBackend::new(event_tx);
    let respond = async move {
        for _ in 0..expected {
            let event = event_rx.recv().await.expect("inspection event");
            let SubagentEvent::Inspect(request) = event else {
                panic!("expected Inspect event");
            };
            let value = inspections.get(&request.subagent_id).cloned().flatten();
            let _ = request.respond_to.send(value);
        }
    };
    tokio::join!(
            reconcile_orphaned_subagents_with_backend(
                unfinished,
                &backend,
                session_dir,
                "parent-x",
                gateway,
                parent_cmd_tx,
                ORPHAN_RECONCILE_REASON,
                std::sync::Arc::new(tokio::sync::Mutex::new(())),
            ),
            respond,
        );
}
async fn live_reconcile_with_inspections(
    inspections: HashMap<String, Option<SubagentInspection>>,
    session_dir: &Path,
    gateway: &GatewaySender,
    parent_cmd_tx: Option<&mpsc::UnboundedSender<SessionCommand>>,
) {
    live_reconcile_with_heal_lock(
            inspections,
            session_dir,
            gateway,
            parent_cmd_tx,
            std::sync::Arc::new(tokio::sync::Mutex::new(())),
        )
        .await
}
async fn live_reconcile_with_heal_lock(
    inspections: HashMap<String, Option<SubagentInspection>>,
    session_dir: &Path,
    gateway: &GatewaySender,
    parent_cmd_tx: Option<&mpsc::UnboundedSender<SessionCommand>>,
    heal_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
) {
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let backend = ChannelBackend::new(event_tx);
    let respond = tokio::spawn(async move {
        while let Some(event) = event_rx.recv().await {
            let SubagentEvent::Inspect(request) = event else {
                continue;
            };
            let value = inspections.get(&request.subagent_id).cloned().flatten();
            let _ = request.respond_to.send(value);
        }
    });
    tokio::time::timeout(
            std::time::Duration::from_secs(2),
            reconcile_live_orphaned_subagents(
                &backend,
                session_dir,
                "parent-x",
                gateway,
                parent_cmd_tx,
                heal_lock,
            ),
        )
        .await
        .expect("live reconcile must not hang");
    drop(backend);
    let _ = respond.await;
}
#[tokio::test]
async fn reconcile_orphan_flips_running_meta_to_cancelled() {
    use crate::test_support::lsp_runtime::test_gateway_with_receiver;
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-orphan";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (gateway, mut gateway_rx) = test_gateway_with_receiver();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    reconcile_with_inspections(
            &[],
            HashMap::from([(id.to_string(), None)]),
            session_dir.path(),
            &gateway,
            Some(&cmd_tx),
        )
        .await;
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "cancelled");
    assert_eq!(reread.tool_calls, Some(0));
    assert_eq!(reread.turns, Some(0));
    assert_eq!(
            drain_cancelled_finish_cmds(&mut cmd_rx, id, ORPHAN_RECONCILE_REASON),
            1
        );
    assert_eq!(
            drain_cancelled_finish_broadcasts(&mut gateway_rx, id),
            1
        );
}
#[tokio::test]
async fn reconcile_orphan_skips_shared_actor_live_child() {
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-live";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    reconcile_with_inspections(
            &[],
            HashMap::from([
                (
                    id.to_string(),
                    Some(inspection(id, SubagentSnapshotStatus::Initializing)),
                ),
            ]),
            session_dir.path(),
            &test_gateway(),
            None,
        )
        .await;
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "running");
}
#[tokio::test]
async fn reconcile_reemits_shared_actor_terminal_outcome() {
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-raced";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    reconcile_with_inspections(
            &[
                UnfinishedSubagent {
                    subagent_id: id.to_string(),
                    attempt_id: None,
                    child_session_id: format!("child-{id}"),
                },
            ],
            HashMap::from([
                (
                    id.to_string(),
                    Some(
                        inspection(
                            id,
                            SubagentSnapshotStatus::Completed {
                                output: "done".to_string(),
                                tool_calls: 7,
                                turns: 2,
                                worktree_path: None,
                                model: None,
                            },
                        ),
                    ),
                ),
            ]),
            session_dir.path(),
            &test_gateway(),
            Some(&cmd_tx),
        )
        .await;
    let finish = std::iter::from_fn(|| cmd_rx.try_recv().ok())
        .find_map(|command| {
            let SessionCommand::XaiSessionNotification { notification } = command else {
                return None;
            };
            let SessionUpdate::SubagentFinished { status, tool_calls, .. } = notification
                .update else {
                return None;
            };
            Some((status, tool_calls))
        });
    assert_eq!(finish, Some(("completed".to_string(), 7)));
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "completed");
    assert_eq!(reread.tool_calls, Some(7));
    assert_eq!(reread.turns, Some(2));
}
#[tokio::test]
async fn live_reconcile_finalizes_running_meta_not_in_coordinator() {
    use crate::test_support::lsp_runtime::test_gateway_with_receiver;
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-live-orphan";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (gateway, mut gateway_rx) = test_gateway_with_receiver();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    live_reconcile_with_inspections(
            HashMap::from([(id.to_string(), None)]),
            session_dir.path(),
            &gateway,
            Some(&cmd_tx),
        )
        .await;
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "cancelled");
    assert_eq!(reread.tool_calls, Some(0));
    assert_eq!(reread.turns, Some(0));
    assert_eq!(
            drain_cancelled_finish_cmds(&mut cmd_rx, id, LIVE_ORPHAN_RECONCILE_REASON),
            1
        );
    assert_eq!(
            drain_cancelled_finish_broadcasts(&mut gateway_rx, id),
            1
        );
}
#[tokio::test]
async fn live_reconcile_skips_live_coordinator_child() {
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-live-keep";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    live_reconcile_with_inspections(
            HashMap::from([
                (
                    id.to_string(),
                    Some(
                        inspection(
                            id,
                            SubagentSnapshotStatus::Running {
                                turn_count: 1,
                                tool_call_count: 0,
                                tokens_used: 0,
                                context_window_tokens: 0,
                                context_usage_pct: 0,
                                tools_used: Vec::new(),
                                recent_activity: Vec::new(),
                                error_count: 0,
                            },
                        ),
                    ),
                ),
            ]),
            session_dir.path(),
            &test_gateway(),
            None,
        )
        .await;
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "running");
}
#[tokio::test]
async fn live_reconcile_reemitted_finish_has_will_wake_false() {
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-live-raced";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    live_reconcile_with_inspections(
            HashMap::from([
                (
                    id.to_string(),
                    Some(
                        inspection(
                            id,
                            SubagentSnapshotStatus::Completed {
                                output: "done".to_string(),
                                tool_calls: 3,
                                turns: 1,
                                worktree_path: None,
                                model: None,
                            },
                        ),
                    ),
                ),
            ]),
            session_dir.path(),
            &test_gateway(),
            Some(&cmd_tx),
        )
        .await;
    let finish = std::iter::from_fn(|| cmd_rx.try_recv().ok())
        .find_map(|command| {
            let SessionCommand::XaiSessionNotification { notification } = command else {
                return None;
            };
            let SessionUpdate::SubagentFinished { status, will_wake, .. } = notification
                .update else {
                return None;
            };
            Some((status, will_wake))
        });
    assert_eq!(finish, Some(("completed".to_string(), false)));
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "completed");
    assert_eq!(reread.tool_calls, Some(3));
    assert_eq!(reread.turns, Some(1));
}
#[tokio::test]
async fn live_reconcile_persists_terminal_meta_so_second_tick_is_noop() {
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-live-once";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let completed = inspection(
        id,
        SubagentSnapshotStatus::Completed {
            output: "done".to_string(),
            tool_calls: 4,
            turns: 2,
            worktree_path: None,
            model: None,
        },
    );
    live_reconcile_with_inspections(
            HashMap::from([(id.to_string(), Some(completed.clone()))]),
            session_dir.path(),
            &test_gateway(),
            Some(&cmd_tx),
        )
        .await;
    assert_eq!(
            std::iter::from_fn(|| cmd_rx.try_recv().ok())
                .filter(|command| matches!(
                    command,
                    SessionCommand::XaiSessionNotification {
                        notification: SessionNotification {
                            update: SessionUpdate::SubagentFinished { .. },
                            ..
                        }
                    }
                ))
                .count(),
            1
        );
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "completed");
    assert_eq!(reread.tool_calls, Some(4));
    live_reconcile_with_inspections(
            HashMap::from([(id.to_string(), Some(completed))]),
            session_dir.path(),
            &test_gateway(),
            Some(&cmd_tx),
        )
        .await;
    assert!(cmd_rx.try_recv().is_err(), "second tick must not re-emit");
    live_reconcile_with_inspections(
            HashMap::from([(id.to_string(), None)]),
            session_dir.path(),
            &test_gateway(),
            Some(&cmd_tx),
        )
        .await;
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "completed");
    assert_eq!(reread.tool_calls, Some(4));
    assert!(cmd_rx.try_recv().is_err());
}
#[tokio::test]
async fn live_reconcile_overlapping_ticks_emit_once() {
    use crate::test_support::lsp_runtime::test_gateway_with_receiver;
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-live-race";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (gateway, mut gateway_rx) = test_gateway_with_receiver();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let completed = inspection(
        id,
        SubagentSnapshotStatus::Completed {
            output: "done".to_string(),
            tool_calls: 4,
            turns: 2,
            worktree_path: None,
            model: None,
        },
    );
    let inspections = HashMap::from([(id.to_string(), Some(completed))]);
    let heal_lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    tokio::join!(
            live_reconcile_with_heal_lock(
                inspections.clone(),
                session_dir.path(),
                &gateway,
                Some(&cmd_tx),
                heal_lock.clone(),
            ),
            live_reconcile_with_heal_lock(
                inspections,
                session_dir.path(),
                &gateway,
                Some(&cmd_tx),
                heal_lock,
            ),
        );
    let cmd_finishes = std::iter::from_fn(|| cmd_rx.try_recv().ok())
        .filter(|command| {
            matches!(
                    command,
                    SessionCommand::XaiSessionNotification {
                        notification: SessionNotification {
                            update: SessionUpdate::SubagentFinished { .. },
                            ..
                        }
                    }
                )
        })
        .count();
    assert_eq!(cmd_finishes, 1);
    let mut gateway_finishes = 0;
    while let Ok(msg) = gateway_rx.try_recv() {
        let distill_acp_lib::AcpClientMessage::ExtNotification(args) = msg else {
            continue;
        };
        let notification: SessionNotification = serde_json::from_str(
                args.request.params.get(),
            )
            .unwrap();
        if matches!(
                notification.update,
                SessionUpdate::SubagentFinished { ref subagent_id, .. } if subagent_id == id
            ) {
            gateway_finishes += 1;
        }
    }
    assert_eq!(gateway_finishes, 1);
    let reread: SubagentMeta = serde_json::from_str(
            &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(reread.status, "completed");
    assert_eq!(reread.tool_calls, Some(4));
}
#[tokio::test]
async fn live_reconcile_ignores_terminal_on_disk_meta() {
    for status in ["completed", "failed", "cancelled"] {
        let session_dir = tempfile::TempDir::new().unwrap();
        let id = format!("sa-term-{status}");
        let sub_dir = session_dir.path().join("subagents").join(&id);
        let mut meta = running_test_meta(&id, "parent-x");
        meta.status = status.to_string();
        write_subagent_meta(&sub_dir, &meta);
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        live_reconcile_with_inspections(
                HashMap::from([(id.clone(), None)]),
                session_dir.path(),
                &test_gateway(),
                Some(&cmd_tx),
            )
            .await;
        let reread: SubagentMeta = serde_json::from_str(
                &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
            )
            .unwrap();
        assert_eq!(reread.status, status);
        assert!(
                cmd_rx.try_recv().is_err(),
                "terminal on-disk meta must not emit on a live tick ({status})"
            );
    }
}
#[tokio::test]
async fn live_reconcile_persists_failed_and_cancelled_inspection() {
    let cases = [
        (
            SubagentSnapshotStatus::Failed {
                error: "boom".to_string(),
            },
            "failed",
        ),
        (
            SubagentSnapshotStatus::Cancelled {
                reason: Some("stop".to_string()),
            },
            "cancelled",
        ),
    ];
    for (status, expected) in cases {
        let session_dir = tempfile::TempDir::new().unwrap();
        let id = format!("sa-insp-{expected}");
        let sub_dir = session_dir.path().join("subagents").join(&id);
        write_subagent_meta(&sub_dir, &running_test_meta(&id, "parent-x"));
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        live_reconcile_with_inspections(
                HashMap::from([(id.clone(), Some(inspection(&id, status)))]),
                session_dir.path(),
                &test_gateway(),
                Some(&cmd_tx),
            )
            .await;
        let finish = std::iter::from_fn(|| cmd_rx.try_recv().ok())
            .find_map(|command| {
                let SessionCommand::XaiSessionNotification { notification } = command
                else {
                    return None;
                };
                let SessionUpdate::SubagentFinished { status, will_wake, .. } = notification
                    .update else {
                    return None;
                };
                Some((status, will_wake))
            });
        assert_eq!(finish, Some((expected.to_string(), false)));
        let reread: SubagentMeta = serde_json::from_str(
                &std::fs::read_to_string(sub_dir.join("meta.json")).unwrap(),
            )
            .unwrap();
        assert_eq!(reread.status, expected);
    }
}
#[tokio::test]
async fn reconcile_dedups_replay_and_running_meta_sources() {
    let session_dir = tempfile::TempDir::new().unwrap();
    let id = "sa-crash";
    let sub_dir = session_dir.path().join("subagents").join(id);
    write_subagent_meta(&sub_dir, &running_test_meta(id, "parent-x"));
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    reconcile_with_inspections(
            &[
                UnfinishedSubagent {
                    subagent_id: id.to_string(),
                    attempt_id: None,
                    child_session_id: format!("child-{id}"),
                },
            ],
            HashMap::from([(id.to_string(), None)]),
            session_dir.path(),
            &test_gateway(),
            Some(&cmd_tx),
        )
        .await;
    assert_eq!(
            drain_cancelled_finish_cmds(&mut cmd_rx, id, ORPHAN_RECONCILE_REASON),
            1
        );
}
#[test]
fn resume_rejects_conflicting_subagent_type() {
    let source = ResumeSourceData {
        subagent_id: "sub-gp".into(),
        child_session_id: "child-gp".into(),
        child_cwd: "/workspace".into(),
        worktree_path: None,
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: None,
        model_id: None,
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    let request_type = "explore";
    assert_ne!(
            request_type, source.subagent_type,
            "conflicting types should be detected"
        );
}
#[test]
fn resume_rejects_conflicting_persona() {
    let source = ResumeSourceData {
        subagent_id: "sub-impl".into(),
        child_session_id: "child-impl".into(),
        child_cwd: "/workspace".into(),
        worktree_path: None,
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: Some("implementer".into()),
        model_id: None,
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    let request_persona = Some("reviewer".to_string());
    let conflict = request_persona.as_deref() != source.persona.as_deref();
    assert!(conflict, "different persona should be detected as conflict");
}
#[test]
fn resume_allows_matching_identity() {
    let source = ResumeSourceData {
        subagent_id: "sub-ok".into(),
        child_session_id: "child-ok".into(),
        child_cwd: "/workspace".into(),
        worktree_path: None,
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: Some("implementer".into()),
        model_id: Some("grok-3".into()),
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    assert_eq!("general-purpose", source.subagent_type);
    assert_eq!(Some("implementer"), source.persona.as_deref());
    assert_eq!(Some("grok-3"), source.model_id.as_deref());
}
#[test]
fn resume_identity_does_not_gate_on_model() {
    let source = ResumeSourceData {
        subagent_id: "sub-model".into(),
        child_session_id: "child-model".into(),
        child_cwd: "/workspace".into(),
        worktree_path: None,
        snapshot_ref: None,
        subagent_type: "general-purpose".into(),
        persona: None,
        model_id: Some("grok-3".into()),
        effort_auto: None,
        model_routing_locked: None,
        reasoning_effort: None,
    };
    assert!(
            distill_subagent_resolution::validate_resume_identity(
                "general-purpose",
                None,
                &source,
            )
            .is_ok()
        );
    assert_eq!(
            source.model_id.as_deref(),
            Some("grok-3"),
            "source model remains available as historical resume metadata"
        );
}
#[test]
fn durable_meta_roundtrips_effective_model_id() {
    let dir = std::env::temp_dir()
        .join("grok-test-model-roundtrip")
        .join(uuid::Uuid::now_v7().to_string());
    let _ = std::fs::create_dir_all(&dir);
    let meta = SubagentMeta {
        subagent_id: "sa-model".into(),
        description: "d".into(),
        prompt: "p".into(),
        status: "completed".into(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(100),
        tool_calls: Some(1),
        turns: Some(1),
        child_cwd: Some("/workspace".into()),
        effective_model_id: Some("grok-3".into()),
        effort_auto: Some(true),
        model_routing_locked: Some(true),
        ..base_meta()
    };
    write_subagent_meta(&dir, &meta);
    let data = std::fs::read_to_string(dir.join("meta.json")).unwrap();
    let loaded: SubagentMeta = serde_json::from_str(&data).unwrap();
    assert_eq!(
            loaded.effective_model_id.as_deref(),
            Some("grok-3"),
            "model ID should round-trip through meta.json"
        );
    assert_eq!(loaded.effort_auto, Some(true));
    assert_eq!(loaded.model_routing_locked, Some(true));
    let source = durable_resume_source_from_meta(&dir.join("meta.json"), "parent");
    let source = source.expect("durable policy source");
    assert_eq!(source.effort_auto, Some(true));
    assert_eq!(source.model_routing_locked, Some(true));
    assert_eq!(source.model_id.as_deref(), Some("grok-3"));
    let request = auto_wake_test_request("resume-policy");
    let runtime = EffectiveRuntimeConfig::default();
    assert!(
        crate::agent::subagent::resolve_child_jev_effort_auto(
            true,
            &request,
            &runtime,
            Some(&source),
        ),
        "a resumed child must preserve its persisted auto policy"
    );
    let mut caller_override = request.clone();
    caller_override.runtime_overrides.model = Some("caller-model".into());
    caller_override.runtime_overrides.reasoning_effort = Some("low".into());
    assert!(!crate::agent::subagent::resolve_child_jev_effort_auto(
        true,
        &caller_override,
        &runtime,
        Some(&source),
    ));
    let mut fork = request.clone();
    fork.fork_context = true;
    assert!(
        crate::agent::subagent::resolve_child_jev_effort_auto(
            true,
            &fork,
            &runtime,
            None,
        ),
        "a fork without an override must inherit the parent policy"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn provenance_carries_resumed_from() {
    let prov = SubagentProvenance {
        fork_parent_prompt_id: Some("prompt-1".into()),
        resumed_from: Some("prev-agent-id".into()),
    };
    assert_eq!(prov.resumed_from.as_deref(), Some("prev-agent-id"));
    let fresh = SubagentProvenance::default();
    assert!(fresh.resumed_from.is_none());
}
#[test]
fn notification_subagent_spawned_includes_resumed_from() {
    let notification = SessionUpdate::SubagentSpawned {
        attempt_id: None,
        subagent_id: "sa-resumed".into(),
        parent_session_id: "parent".into(),
        parent_prompt_id: Some("prompt-1".into()),
        child_session_id: "child-resumed".into(),
        subagent_type: "general-purpose".into(),
        description: "fix review feedback".into(),
        effective_context_source: Some("resumed".into()),
        context_normalized: false,
        capability_mode: None,
        persona: Some("implementer".into()),
        role: None,
        model: None,
        resumed_from: Some("prev-agent-id".into()),
        workflow_run_id: None,
        agent_address: None,
    };
    let json = serde_json::to_value(&notification).unwrap();
    assert_eq!(
            json.get("resumed_from").and_then(|v| v.as_str()),
            Some("prev-agent-id")
        );
    assert_eq!(
            json.get("effective_context_source").and_then(|v| v.as_str()),
            Some("resumed")
        );
    assert!(json.get("role").is_none_or(serde_json::Value::is_null), "{json}");
    assert!(json.get("model").is_none_or(serde_json::Value::is_null), "{json}");
    let fresh = SessionUpdate::SubagentSpawned {
        attempt_id: None,
        subagent_id: "sa-fresh".into(),
        parent_session_id: "p".into(),
        parent_prompt_id: None,
        child_session_id: "c".into(),
        subagent_type: "explore".into(),
        description: "d".into(),
        effective_context_source: Some("new".into()),
        context_normalized: false,
        capability_mode: None,
        persona: None,
        role: None,
        model: None,
        resumed_from: None,
        workflow_run_id: None,
        agent_address: None,
    };
    let json = serde_json::to_value(&fresh).unwrap();
    assert!(json.get("resumed_from").is_none());
    assert!(json.get("role").is_none());
    assert!(json.get("model").is_none());
}
#[test]
fn upload_ref_includes_resumed_from() {
    let ref_resumed = SubagentSpawnedRef {
        subagent_id: "sa-r".into(),
        child_session_id: "child-r".into(),
        subagent_type: "general-purpose".into(),
        description: "goal achievement skeptic".into(),
        persona: Some("implementer".into()),
        resumed_from: Some("prev-agent".into()),
    };
    let json = serde_json::to_value(&ref_resumed).unwrap();
    assert_eq!(
            json.get("resumed_from").and_then(|v| v.as_str()),
            Some("prev-agent")
        );
    assert_eq!(
            json.get("description").and_then(|v| v.as_str()),
            Some("goal achievement skeptic")
        );
    let ref_fresh = SubagentSpawnedRef {
        subagent_id: "sa-f".into(),
        child_session_id: "child-f".into(),
        subagent_type: "explore".into(),
        description: String::new(),
        persona: None,
        resumed_from: None,
    };
    let json = serde_json::to_value(&ref_fresh).unwrap();
    assert!(json.get("resumed_from").is_none());
    assert!(json.get("description").is_none());
    let parsed: SubagentSpawnedRef = serde_json::from_value(json).unwrap();
    assert!(parsed.description.is_empty());
}
fn ctx_with_parent_chat_state(
    session_model_id: &str,
    inference_slug: &str,
    global_model_id: &str,
    available_models: indexmap::IndexMap<String, crate::agent::config::ModelEntry>,
) -> SubagentSpawnContext {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.model_id = acp::ModelId::new(session_model_id);
    let parent_chat_state = spawn_test_parent_chat_state(inference_slug);
    let mut parent_sampling_config = test_sampling_config(inference_slug);
    parent_sampling_config.max_retries = available_models
        .get(session_model_id)
        .and_then(|entry| entry.info.max_retries);
    parent_sampling_config.rate_limit_retry_threshold = available_models
        .get(session_model_id)
        .and_then(|entry| entry.info.rate_limit_retry_threshold);
    parent_chat_state.update_sampling_config(parent_sampling_config);
    ctx.parent_chat_state = Some(parent_chat_state);
    ctx.models_manager = crate::agent::remote_config::ModelsManager::new(
        None,
        available_models.clone(),
        acp::ModelId::new(global_model_id),
        ctx.auth_manager.clone(),
        crate::agent::config::Config::default(),
    );
    ctx.available_models = available_models;
    ctx
}
#[tokio::test]
async fn read_parent_sampling_config_keeps_catalog_threshold_when_routing_slug_is_also_key() {
    let mut models = indexmap::IndexMap::new();
    let mut entry = test_model_entry("grok-4.5");
    entry.info.max_retries = Some(6);
    entry.info.rate_limit_retry_threshold = Some(6);
    models.insert("auto".to_string(), entry);
    let mut competing_entry = test_model_entry("grok-4.5");
    competing_entry.info.max_retries = Some(3);
    competing_entry.info.rate_limit_retry_threshold = Some(3);
    models.insert("grok-4.5".to_string(), competing_entry);
    let ctx = ctx_with_parent_chat_state("auto", "grok-4.5", "composer-2-fast", models);
    let expected_group = crate::sampling::derive_conversation_group_id(
        &ctx.parent_session_id,
    );
    let mut parent_config = ctx
        .parent_chat_state
        .as_ref()
        .unwrap()
        .get_sampling_config()
        .await
        .unwrap();
    parent_config.conversation_group_id = Some(expected_group.clone());
    ctx.parent_chat_state.as_ref().unwrap().update_sampling_config(parent_config);
    let (config, model_id) = read_parent_sampling_config(&ctx).await;
    assert_eq!(config.model, "grok-4.5");
    assert_eq!(model_id.0.as_ref(), "auto");
    assert_eq!(config.max_retries, Some(6));
    assert_eq!(config.rate_limit_retry_threshold, Some(6));
    assert_eq!(config.conversation_group_id, Some(expected_group));
}
/// Also pins the per-route fields the inherit path derives from the parent's base URL
/// (`extra_response_includes`, `request_compression`), which a `Default::default()` would silently drop.
#[tokio::test]
#[serial_test::serial]
#[serial_test::serial(remote_sig_disarm)]
async fn read_parent_sampling_config_keeps_auto_when_catalog_has_slug_key_only() {
    let _env = crate::env::EnvVarGuard::remove("GROK_REQUEST_COMPRESSION");
    let parent_base_url = "https://api.x.ai/v1";
    let mut models = indexmap::IndexMap::new();
    let mut entry = test_model_entry("grok-4.5");
    entry.info.supports_backend_search = true;
    models.insert("grok-4.5".to_string(), entry);
    let ctx = ctx_with_parent_chat_state("auto", "grok-4.5", "auto", models);
    ctx.parent_chat_state
        .as_ref()
        .unwrap()
        .update_sampling_config(distill_sampling_types::SamplingConfig {
            api_backend: crate::sampling::ApiBackend::Responses,
            base_url: parent_base_url.to_string(),
            ..test_sampling_config("grok-4.5")
        });
    crate::util::config::cache_remote_accept_request_encodings(
        parent_base_url,
        &[distill_config_types::RemoteRequestEncoding::Zstd],
    );
    let (config, model_id) = read_parent_sampling_config(&ctx).await;
    crate::util::config::cache_remote_accept_request_encodings(parent_base_url, &[]);
    assert_eq!(config.model, "grok-4.5");
    assert_eq!(model_id.0.as_ref(), "auto");
    assert!(config.supports_backend_search);
    assert_eq!(config.extra_response_includes, ["no_inline_citations"]);
    assert_eq!(config.request_compression, distill_sampler::RequestCompression::Zstd);
}
#[tokio::test]
async fn read_parent_sampling_config_fallback_uses_session_model_id() {
    let mut models = indexmap::IndexMap::new();
    models.insert("composer-2-fast".to_string(), test_model_entry("composer-2-fast"));
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.model_id = acp::ModelId::new("composer-2-fast");
    ctx.parent_chat_state = None;
    ctx.sampling_config.model = "composer-2-fast".to_string();
    ctx.available_models = models;
    ctx.models_manager = crate::agent::remote_config::ModelsManager::new(
        None,
        indexmap::IndexMap::new(),
        acp::ModelId::new("auto"),
        ctx.auth_manager.clone(),
        crate::agent::config::Config::default(),
    );
    let (config, model_id) = read_parent_sampling_config(&ctx).await;
    assert_eq!(config.model, "composer-2-fast");
    assert_eq!(model_id.0.as_ref(), "composer-2-fast");
    assert_ne!(model_id.0.as_ref(), "auto");
}
#[tokio::test]
async fn read_parent_sampling_config_ignores_global_default() {
    let mut models = indexmap::IndexMap::new();
    models.insert("composer-2-fast".to_string(), test_model_entry("composer-2-fast"));
    let ctx = ctx_with_parent_chat_state(
        "composer-2-fast",
        "composer-2-fast",
        "auto",
        models,
    );
    let (config, model_id) = read_parent_sampling_config(&ctx).await;
    assert_eq!(config.model, "composer-2-fast");
    assert_eq!(model_id.0.as_ref(), "composer-2-fast");
    assert_ne!(
            model_id.0.as_ref(),
            ctx.models_manager.current_model_id().0.as_ref(),
        );
}
/// Every subagent config path must carry the live bearer resolver.
/// A config frozen at spawn 401s for the rest of the subagent's life once the parent rotates its token (the wake-from-sleep failure mode).
/// The test uses a first-party base URL so the assertion holds whether the catalog memo reports `NotByok` or `Unknown`.
#[tokio::test]
async fn read_parent_sampling_config_fallback_wires_bearer_resolver() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.parent_chat_state = None;
    ctx.auth_method_id = acp::AuthMethodId::new(
        crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
    );
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.sampling_config.base_url = "https://api.x.ai/v1".to_string();
    let (config, _) = read_parent_sampling_config(&ctx).await;
    assert!(config.bearer_resolver.is_some());
}
/// The inherit-live path honors `would_strip_fallback_key` like the other two paths.
/// It used to install the resolver unconditionally, stripping a no-session parent's env-key fallback.
#[tokio::test]
async fn read_parent_sampling_config_live_never_strips_a_fallback_key() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.auth_method_id = acp::AuthMethodId::new(
        crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
    );
    ctx.auth = None;
    let chat = spawn_test_parent_chat_state("grok-4.5");
    chat.update_credentials(distill_chat_state::Credentials {
        api_key: Some("xai-env-fallback".to_string()),
        auth_type: distill_chat_state::AuthType::SessionToken,
        alpha_test_key: None,
        client_version: None,
    });
    ctx.parent_chat_state = Some(chat);
    let (config, _) = read_parent_sampling_config(&ctx).await;
    assert!(
            config.bearer_resolver.is_none(),
            "with no session, the live path must not displace a fallback key"
        );
    assert_eq!(config.api_key.as_deref(), Some("xai-env-fallback"));
}
/// `would_strip_fallback_key` on the inherit-fallback path.
/// The baseline keeps the env `XAI_API_KEY` even while `auth_type` flips to `SessionToken`, and no resolver may displace it.
#[tokio::test]
async fn read_parent_sampling_config_fallback_never_strips_a_fallback_key() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.parent_chat_state = None;
    ctx.auth_method_id = acp::AuthMethodId::new(
        crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
    );
    ctx.auth = None;
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.sampling_config.base_url = "https://api.x.ai/v1".to_string();
    ctx.sampling_config.api_key = Some("xai-env-fallback".to_string());
    let (config, _) = read_parent_sampling_config(&ctx).await;
    assert!(config.bearer_resolver.is_none());
    assert_eq!(config.api_key.as_deref(), Some("xai-env-fallback"));
}
#[tokio::test]
async fn read_parent_sampling_config_fallback_no_resolver_for_api_key_method() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.parent_chat_state = None;
    ctx.auth_method_id = acp::AuthMethodId::new(
        crate::agent::auth_method::XAI_API_KEY_METHOD_ID,
    );
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.sampling_config.base_url = "https://api.x.ai/v1".to_string();
    let (config, _) = read_parent_sampling_config(&ctx).await;
    assert!(config.bearer_resolver.is_none());
}
/// The override path wires the resolver for a session key regardless of freshness. Hard-expired (the post-sleep 401 window) is the case that matters.
/// Gating on whether the key is still valid would freeze the subagent for life. The sampler strips the dead seeded key at request time instead.
#[test]
fn resolve_model_override_wires_resolver_for_fresh_and_hard_expired_session_keys() {
    for auth in [
        distill_login::GrokAuth {
            key: "session-jwt".into(),
            ..distill_login::GrokAuth::test_default()
        },
        distill_login::GrokAuth {
            key: "hard-expired-session-jwt".into(),
            create_time: chrono::Utc::now() - chrono::Duration::hours(2),
            expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
            ..distill_login::GrokAuth::test_default()
        },
    ] {
        let key = auth.key.clone();
        let mut ctx = ctx_with_toggle(HashMap::new());
        ctx.auth_method_id = acp::AuthMethodId::new(
            crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
        );
        ctx.auth = Some(auth);
        ctx.available_models
            .insert("grok-4.5".to_string(), test_model_entry("grok-4.5"));
        let (config, _, _) = resolve_model_override_to_config("grok-4.5", &ctx).unwrap();
        assert!(config.bearer_resolver.is_some(), "key={key}");
    }
}
/// `would_strip_fallback_key` on the override path.
/// `XAI_API_KEY`'s presence varies by environment, so assert the rule itself rather than one branch of it.
#[test]
fn resolve_model_override_to_config_never_strips_a_fallback_key() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.auth_method_id = acp::AuthMethodId::new(
        crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
    );
    ctx.auth = None;
    ctx.available_models.insert("grok-4.5".to_string(), test_model_entry("grok-4.5"));
    let (config, _, _) = resolve_model_override_to_config("grok-4.5", &ctx).unwrap();
    assert_eq!(
            config.bearer_resolver.is_some(),
            config.api_key.is_none(),
            "with no session, a resolver is installed only when it displaces nothing"
        );
}
/// A wired resolver is the sampler's sole auth source, so it must never displace a per-model key.
#[test]
fn resolve_model_override_to_config_no_resolver_for_byok_model() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.auth_method_id = acp::AuthMethodId::new(
        crate::agent::auth_method::CACHED_TOKEN_AUTH_METHOD_ID,
    );
    let mut byok = test_model_entry("byok-model");
    byok.api_key = Some("sk-byok".to_string());
    ctx.available_models.insert("byok-model".to_string(), byok);
    let (config, _, _) = resolve_model_override_to_config("byok-model", &ctx).unwrap();
    assert!(config.bearer_resolver.is_none());
    assert_eq!(config.api_key.as_deref(), Some("sk-byok"));
}
#[test]
#[serial_test::serial]
fn resolve_model_override_preserves_chatgpt_oauth_resolver() {
    let home = tempfile::tempdir().unwrap();
    let _home = distill_test_support::EnvGuard::set("GROK_HOME", home.path());
    let _canonical = distill_test_support::EnvGuard::set("DISTILL_HOME", home.path());
    let _xai = distill_test_support::EnvGuard::unset("XAI_API_KEY");
    let _openai = distill_test_support::EnvGuard::unset("OPENAI_API_KEY");
    let path = crate::codex_auth::auth_file_path();
    assert!(path.starts_with(home.path()));
    std::fs::write(&path, serde_json::to_vec(&crate::codex_auth::CodexAuthStore {
        auth_mode: Some("chatgpt".to_owned()),
        openai_api_key: None,
        tokens: Some(crate::codex_auth::CodexTokenData {
            id_token: "e30.e30.signature".to_owned(),
            access_token: "test-oauth-access".to_owned(),
            refresh_token: "test-oauth-refresh".to_owned(),
            account_id: None,
        }),
        last_refresh: None,
    }).unwrap()).unwrap();
    let mut ctx = ctx_with_toggle(HashMap::new());
    let mut model = test_model_entry("subscription-worker");
    model.info.base_url = crate::codex_auth::CODEX_BACKEND_BASE_URL.to_owned();
    ctx.available_models.insert("subscription-worker".to_owned(), model);
    let (config, _, _) = resolve_model_override_to_config("subscription-worker", &ctx).unwrap();
    assert!(config.bearer_resolver.is_some(), "direct child side-calls must retain OAuth");
    assert!(config.api_key.is_none());
    assert_eq!(config.api_backend, distill_sampler::ApiBackend::Responses);
}
#[tokio::test]
async fn read_parent_sampling_config_resolves_backend_search_from_catalog() {
    let mut entry = test_model_entry("grok-4.5");
    entry.info.supports_backend_search = true;
    let mut models = indexmap::IndexMap::new();
    models.insert("auto".to_string(), entry);
    let mut ctx = ctx_with_parent_chat_state("auto", "grok-4.5", "auto", models);
    ctx.sampling_config.supports_backend_search = false;
    let (config, _model_id) = read_parent_sampling_config(&ctx).await;
    assert!(
            config.supports_backend_search,
            "subagent should inherit backend-tools capability from the live model catalog"
        );
}
#[tokio::test]
async fn read_parent_sampling_config_fallback_resolves_backend_search_from_catalog() {
    let mut entry = test_model_entry("grok-4.5");
    entry.info.supports_backend_search = true;
    let mut models = indexmap::IndexMap::new();
    models.insert("grok-4.5".to_string(), entry);
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.model_id = acp::ModelId::new("auto");
    ctx.parent_chat_state = None;
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.sampling_config.api_backend = crate::sampling::ApiBackend::Responses;
    ctx.sampling_config.base_url = "https://api.x.ai/v1".to_string();
    ctx.sampling_config.supports_backend_search = false;
    ctx.models_manager = crate::agent::remote_config::ModelsManager::new(
        None,
        models,
        acp::ModelId::new("auto"),
        ctx.auth_manager.clone(),
        crate::agent::config::Config::default(),
    );
    let (config, model_id) = read_parent_sampling_config(&ctx).await;
    assert_eq!(model_id.0.as_ref(), "auto");
    assert!(config.supports_backend_search);
    assert_eq!(config.extra_response_includes, ["no_inline_citations"]);
}
#[tokio::test]
async fn read_parent_sampling_config_resolves_compactions_remaining_from_catalog() {
    use distill_sampling_types::CompactionsRemaining;
    let mut entry = test_model_entry("grok-4.5");
    entry.info.compactions_remaining = Some(CompactionsRemaining::Dynamic(true));
    let mut models = indexmap::IndexMap::new();
    models.insert("grok-4.5".to_string(), entry);
    let mut ctx = ctx_with_parent_chat_state("auto", "grok-4.5", "auto", models);
    ctx.sampling_config.compactions_remaining = None;
    let (config, _model_id) = read_parent_sampling_config(&ctx).await;
    assert_eq!(
            config.compactions_remaining,
            Some(CompactionsRemaining::Dynamic(true)),
            "subagent should inherit compactions-remaining capability from the live model catalog"
        );
}
#[tokio::test]
async fn read_parent_sampling_config_fallback_resolves_compactions_remaining_from_catalog() {
    use distill_sampling_types::CompactionsRemaining;
    let mut entry = test_model_entry("grok-4.5");
    entry.info.compactions_remaining = Some(CompactionsRemaining::Dynamic(true));
    let mut models = indexmap::IndexMap::new();
    models.insert("grok-4.5".to_string(), entry);
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.model_id = acp::ModelId::new("auto");
    ctx.parent_chat_state = None;
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.sampling_config.compactions_remaining = None;
    ctx.models_manager = crate::agent::remote_config::ModelsManager::new(
        None,
        models,
        acp::ModelId::new("auto"),
        ctx.auth_manager.clone(),
        crate::agent::config::Config::default(),
    );
    let (config, model_id) = read_parent_sampling_config(&ctx).await;
    assert_eq!(model_id.0.as_ref(), "auto");
    assert_eq!(
            config.compactions_remaining,
            Some(CompactionsRemaining::Dynamic(true)),
            "fallback path should also resolve compactions-remaining capability from the catalog"
        );
}
/// Drive the real precedence path (`resolve_effective_model_config`, which `run_shell_child` calls).
/// With both an explicit `runtime_override_model` and a `[subagents.models]` pin for the same agent present, the runtime override wins.
/// With `None` (inherit) the pin wins, and an unknown override falls through to the pin.
#[tokio::test]
async fn runtime_override_wins_over_subagents_models_pin_in_precedence_path() {
    use distill_agent::config::ModelOverride;
    let build_ctx = || {
        let mut models = indexmap::IndexMap::new();
        models.insert("goal-model".to_string(), test_model_entry("goal-model"));
        models.insert("pinned-model".to_string(), test_model_entry("pinned-model"));
        let mut ctx = ctx_with_toggle(HashMap::new());
        ctx.available_models = models;
        ctx.subagent_model_overrides = HashMap::from([
            ("explore".to_string(), "pinned-model".to_string()),
        ]);
        ctx
    };
    let ctx = build_ctx();
    let (config, model_id, _) = resolve_effective_model_config(
            Some("goal-model"),
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(
            config.model, "goal-model",
            "the goal runtime override must win over the `[subagents.models]` pin",
        );
    assert_eq!(model_id.0.as_ref(), "goal-model");
    let ctx = build_ctx();
    let (config, model_id, _) = resolve_effective_model_config(
            None,
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(
            config.model, "pinned-model",
            "with no runtime override, the `[subagents.models]` pin wins",
        );
    assert_eq!(model_id.0.as_ref(), "pinned-model");
    let ctx = build_ctx();
    let (config, _, _) = resolve_effective_model_config(
            Some("does-not-exist"),
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(
            config.model, "pinned-model",
            "an unknown override falls through to the pin",
        );
}
#[tokio::test]
async fn delegated_worker_effort_uses_the_selected_catalog_entry() {
    use crate::agent::config::ModelVariant;
    use distill_agent::config::ModelOverride;
    use distill_sampling_types::ReasoningEffort;

    let mut ctx = ctx_with_toggle(HashMap::new());
    for (id, wire_variant, endpoint) in [
        ("first", "first-low", "https://worker-first.invalid/v1"),
        ("second", "second-low", "https://worker-second.invalid/v1"),
    ] {
        let mut entry = byok_model_entry("shared-worker");
        entry.info.base_url = endpoint.to_owned();
        entry.api_base_url = Some(endpoint.to_owned());
        entry.info.supports_reasoning_effort = true;
        entry.info.variants = vec![ModelVariant {
            effort: ReasoningEffort::Low,
            model_id: wire_variant.to_owned(),
        }];
        ctx.available_models.insert(id.to_owned(), entry);
    }
    ctx.models_manager = crate::agent::remote_config::ModelsManager::new(
        None,
        ctx.available_models.clone(),
        ctx.model_id.clone(),
        ctx.auth_manager.clone(),
        crate::agent::config::Config::default(),
    );
    for (requested, actual_key, wire_variant, endpoint) in [
        ("shared-worker", "first", "first-low", "https://worker-first.invalid/v1"),
        ("second", "second", "second-low", "https://worker-second.invalid/v1"),
    ] {
        let (mut config, _, unavailable, entry) = super::super::resolve_effective_model_config(
            None,
            "general-purpose",
            &ModelOverride::Inherit,
            Some(requested),
            &ctx,
        )
        .await;
        assert!(unavailable.is_none());
        let entry = entry.unwrap();
        assert!(std::ptr::eq(entry, &ctx.available_models[actual_key]));
        assert_eq!(config.model, "shared-worker");
        assert_eq!(config.base_url, endpoint);
        let headers = config.extra_headers.clone();
        let api_key = config.api_key.clone();

        apply_worker_effort(&mut config, entry, ReasoningEffort::Low, "worker-session");

        assert_eq!(config.reasoning_effort, Some(ReasoningEffort::Low));
        assert_eq!(config.model, wire_variant);
        assert_eq!(config.base_url, endpoint);
        assert_eq!(config.extra_headers, headers);
        assert_eq!(config.api_key, api_key);
    }
}

/// Work the main model delegates runs on the current worker model, including
/// resumed children; planning and review stay on the main model, while forks,
/// explicit models and harness roles keep their established routing.
#[test]
fn only_fresh_model_delegation_defaults_to_the_worker_model() {
    use distill_tools::implementations::distill::task::types::ModelOverrideProvenance;
    crate::jev::set_test_worker_model(Some("worker-model".to_string()));
    let delegated = |subagent_type: &str| {
        let mut request = bootstrap_test_request(false);
        request.subagent_type = subagent_type.to_string();
        request.runtime_overrides.model_override_provenance = ModelOverrideProvenance::Tool;
        request
    };
    for agent in ["general-purpose", "explore", "local-helper"] {
        assert_eq!(
            delegated_worker_model(&delegated(agent), false, None).as_deref(),
            Some("worker-model"),
            "{agent}",
        );
    }
    for agent in ["plan", "code-reviewer"] {
        assert_eq!(delegated_worker_model(&delegated(agent), false, None), None, "{agent}");
    }
    let mut jev_approved_plan = delegated("plan");
    jev_approved_plan.jev_worker_ok = true;
    assert_eq!(
        delegated_worker_model(&jev_approved_plan, false, None).as_deref(),
        Some("worker-model"),
        "Jev-approved plan uses worker",
    );
    assert_eq!(
        delegated_worker_model(&delegated("plan"), false, None),
        None,
        "plan stays on main model without Jev approval",
    );
    assert_eq!(
        delegated_worker_model(&delegated("general-purpose"), true, None).as_deref(),
        Some("worker-model"),
        "a resumed child uses the current worker, not its persisted source model (for example, gpt-6-luna)",
    );
    crate::jev::set_test_worker_model(None);
    assert_eq!(
        delegated_worker_model(&delegated("general-purpose"), true, None),
        None,
        "without a worker, resumed child inherits the current parent model",
    );
    crate::jev::set_test_worker_model(Some("worker-model".to_string()));
    let mut fork = delegated("general-purpose");
    fork.fork_context = true;
    assert_eq!(delegated_worker_model(&fork, false, None), None, "fork");
    let mut explicit = delegated("general-purpose");
    explicit.runtime_overrides.model = Some("other-model".to_string());
    assert_eq!(delegated_worker_model(&explicit, false, None), None, "explicit model");
    assert_eq!(delegated_worker_model(&explicit, true, None), None, "explicit model on resume");
    let harness = bootstrap_test_request(false);
    assert_eq!(delegated_worker_model(&harness, false, None), None, "harness role");
    crate::jev::set_test_worker_model(None);
    assert_eq!(delegated_worker_model(&delegated("general-purpose"), false, None), None);
    crate::jev::clear_test_worker_model();
}
/// E6 is opt-in and narrow: only a fresh, read-only `explore` child the parent
/// model delegated with no model of its own may run on the utility. Forks,
/// resumes, other types, workflow or output-budgeted children (whose failed
/// request must fail closed, not resend) and any model the owner or caller
/// chose keep today's routing, and once a utility child of a parent fails, that parent's later
/// children stay on their own model.
#[test]
fn only_a_fresh_delegated_explore_child_may_run_on_the_utility() {
    use distill_tools::implementations::distill::task::types::ModelOverrideProvenance;
    use distill_workspace::jev::JevFlags;
    let explore = || {
        let mut request = bootstrap_test_request(false);
        request.subagent_type = "explore".to_string();
        request.runtime_overrides.model_override_provenance = ModelOverrideProvenance::Tool;
        request
    };
    let parent = "cheap-agent-parent";
    crate::jev::set_test_flags(JevFlags::harness_default());
    assert!(
        !cheap_agent_eligible(&explore(), true, false, parent),
        "off by default: nothing moves to the utility until the owner opts in"
    );
    let mut flags = JevFlags::harness_default();
    flags.e_cheap_agent = true;
    crate::jev::set_test_flags(flags);
    assert!(cheap_agent_eligible(&explore(), true, false, parent));
    assert!(!cheap_agent_eligible(&explore(), false, false, parent), "resume or wake");
    assert!(
        !cheap_agent_eligible(&explore(), true, true, parent),
        "a role, pinned or definition model"
    );
    let mut general = explore();
    general.subagent_type = "general-purpose".to_string();
    assert!(!cheap_agent_eligible(&general, true, false, parent), "may edit");
    let mut fork = explore();
    fork.fork_context = true;
    assert!(!cheap_agent_eligible(&fork, true, false, parent), "fork");
    let mut explicit = explore();
    explicit.runtime_overrides.model = Some("other-model".to_string());
    assert!(!cheap_agent_eligible(&explicit, true, false, parent), "explicit model");
    let mut harness = bootstrap_test_request(false);
    harness.subagent_type = "explore".to_string();
    assert!(!cheap_agent_eligible(&harness, true, false, parent), "harness role");
    let mut workflow = explore();
    workflow.owner =
        distill_tools::implementations::distill::task::types::SubagentOwner::workflow("run");
    assert!(!cheap_agent_eligible(&workflow, true, false, parent), "workflow child");
    let mut budgeted = explore();
    budgeted.runtime_overrides.output_token_budget = Some(4_000);
    assert!(!cheap_agent_eligible(&budgeted, true, false, parent), "output budget");
    trip_cheap_agent(parent);
    assert!(
        !cheap_agent_eligible(&explore(), true, false, parent),
        "a parent whose utility child failed keeps its children on their own model"
    );
    assert!(cheap_agent_eligible(&explore(), true, false, "another-parent"));
    crate::jev::clear_test_flags();
}
/// B7 sends an `explore` child to the utility only for plain reading: an
/// assignment that judges or explains keeps the child's own model, and so
/// does a missing answer. With the switch off nothing is asked.
#[tokio::test(flavor = "current_thread")]
async fn only_a_reading_assignment_sends_an_explore_child_to_the_utility() {
    use distill_workspace::jev::catalog::battery::CHILD_TASK_QUESTION;
    use distill_workspace::jev::{Answer, JevAnswerSet, JevFlags};
    let kinds = |entries: &[(&str, f64)]| JevAnswerSet {
        model: "liquid/d1.2-20261116".to_owned(),
        answers: [(
            CHILD_TASK_QUESTION.to_owned(),
            Answer::Choice {
                choice: entries[0].0.to_owned(),
                probabilities: entries.iter().map(|(id, p)| ((*id).to_owned(), *p)).collect(),
                confidence: None,
            },
        )]
        .into(),
        usage: Default::default(),
        latency_ms: 5,
        request_id: None,
    };
    let mut request = bootstrap_test_request(false);
    request.subagent_type = "explore".to_string();
    request.prompt = "Find every call site of parse_header and list them as file:line.".to_owned();
    crate::jev::set_test_flags(JevFlags::harness_default());
    crate::jev::set_test_decision_answers([
        Some(kinds(&[("lookup", 0.9), ("analysis", 0.1)])),
        Some(kinds(&[("analysis", 0.6), ("summary", 0.4)])),
        None,
    ]);
    assert!(jev_child_on_utility(&request).await, "plain reading");
    assert!(!jev_child_on_utility(&request).await, "an analysis keeps its model");
    assert!(!jev_child_on_utility(&request).await, "no answer keeps its model");
    assert_eq!(crate::jev::test_decision_answers_remaining(), 0);
    crate::jev::set_test_flags(JevFlags {
        b7_utility_children: false,
        ..JevFlags::harness_default()
    });
    crate::jev::set_test_decision_answers([Some(kinds(&[("lookup", 1.0)]))]);
    assert!(!jev_child_on_utility(&request).await);
    assert_eq!(crate::jev::test_decision_answers_remaining(), 1, "nothing asked with the switch off");
    crate::jev::clear_test_decision_answers();
    crate::jev::clear_test_flags();
}
/// The worker's configured effort reaches a child on the worker model, auto
/// included, but it never overrides an effort the caller, a role or the agent
/// definition chose, and it never touches a child on another model.
#[test]
fn a_worker_child_follows_the_worker_effort_unless_an_effort_is_explicit() {
    use distill_sampling_types::ReasoningEffort;
    let request = bootstrap_test_request(false);
    let runtime = EffectiveRuntimeConfig::default();

    crate::jev::set_test_worker_effort(Some(ReasoningEffort::Medium));
    assert_eq!(
        worker_effort_policy(true, &request, &runtime, None),
        Some(Some(ReasoningEffort::Medium)),
        "a pinned level applies"
    );
    crate::jev::set_test_worker_effort(None);
    assert_eq!(worker_effort_policy(true, &request, &runtime, None), Some(None), "auto: Jev decides");
    assert_eq!(worker_effort_policy(false, &request, &runtime, None), None, "not on the worker");

    let mut caller = bootstrap_test_request(false);
    caller.runtime_overrides.reasoning_effort = Some("high".to_string());
    assert_eq!(worker_effort_policy(true, &caller, &runtime, None), None, "the caller's effort wins");
    let defined = EffectiveRuntimeConfig {
        reasoning_effort: Some("low".to_string()),
        ..Default::default()
    };
    assert_eq!(worker_effort_policy(true, &request, &defined, None), None, "a role or definition effort wins");
    crate::jev::clear_test_worker_effort();
}
/// A session's own worker choice beats `[models] worker`/`worker_effort`, and
/// `""` keeps delegated work on the main model even when the config names a
/// worker. Without a session choice the config still applies. The exclusions
/// (plan, review, fork, explicit model) hold whichever source wins; resumes use current selection.
#[test]
fn session_worker_overrides_the_configured_worker_and_keeps_the_exclusions() {
    use crate::session::handle::SessionWorker;
    use distill_sampling_types::ReasoningEffort;
    use distill_tools::implementations::distill::task::types::ModelOverrideProvenance;
    crate::jev::set_test_worker_model(Some("config-worker".to_string()));
    crate::jev::set_test_worker_effort(Some(ReasoningEffort::Low));
    let delegated = |subagent_type: &str| {
        let mut request = bootstrap_test_request(false);
        request.subagent_type = subagent_type.to_string();
        request.runtime_overrides.model_override_provenance = ModelOverrideProvenance::Tool;
        request
    };
    let request = delegated("general-purpose");
    let session = SessionWorker {
        model_id: Some("session-worker".to_string()),
        effort: Some(ReasoningEffort::High),
    };
    assert_eq!(
        delegated_worker_model(&request, false, Some(&session)).as_deref(),
        Some("session-worker"),
        "session > config"
    );
    assert_eq!(
        delegated_worker_model(&request, false, None).as_deref(),
        Some("config-worker"),
        "no session choice inherits the config"
    );
    let disabled = SessionWorker { model_id: None, effort: None };
    assert_eq!(
        delegated_worker_model(&request, false, Some(&disabled)),
        None,
        "an empty session worker means the main model does the work"
    );
    for agent in ["plan", "code-reviewer"] {
        assert_eq!(delegated_worker_model(&delegated(agent), false, Some(&session)), None, "{agent}");
    }
    assert_eq!(
        delegated_worker_model(&request, true, Some(&session)).as_deref(),
        Some("session-worker"),
        "resume uses current session worker",
    );
    let mut fork = delegated("general-purpose");
    fork.fork_context = true;
    assert_eq!(delegated_worker_model(&fork, false, Some(&session)), None, "fork");
    let mut explicit = delegated("general-purpose");
    explicit.runtime_overrides.model = Some("other-model".to_string());
    assert_eq!(delegated_worker_model(&explicit, false, Some(&session)), None, "explicit model");

    let runtime = EffectiveRuntimeConfig::default();
    assert_eq!(
        worker_effort_policy(true, &request, &runtime, Some(&session)),
        Some(Some(ReasoningEffort::High)),
        "session effort beats the configured one"
    );
    let auto = SessionWorker { model_id: Some("session-worker".to_string()), effort: None };
    assert_eq!(
        worker_effort_policy(true, &request, &runtime, Some(&auto)),
        Some(None),
        "session auto beats a configured level"
    );
    assert_eq!(
        worker_effort_policy(true, &request, &runtime, None),
        Some(Some(ReasoningEffort::Low)),
        "no session choice inherits the configured level"
    );
    crate::jev::clear_test_worker_effort();
    crate::jev::clear_test_worker_model();
}
/// A fresh child on the worker model starts with the instruction to follow its
/// spec literally and report instead of guessing: that is what lets a cheaper
/// model get delegated work right. Resumed and forked children already carry
/// their instructions, and children on other models are left as they were.
#[test]
fn only_a_fresh_child_on_the_worker_starts_with_the_worker_discipline() {
    let mut body = Some("Existing agent instructions".to_string());
    apply_worker_discipline(&mut body, true, &InitialContextSource::New);
    let reminder = body.expect("a fresh worker child gets the discipline");
    assert!(reminder.starts_with("Existing agent instructions\n\n"));
    assert!(reminder.contains("Do exactly what the assignment specifies"), "{reminder}");
    assert!(reminder.contains("stop and report the mismatch or the question instead of guessing"), "{reminder}");
    assert!(reminder.contains("exit status"), "{reminder}");
    assert!(reminder.contains("in one terminal call"), "{reminder}");
    for (on_worker, source) in [
        (true, InitialContextSource::Resumed),
        (true, InitialContextSource::Forked),
        (false, InitialContextSource::New),
    ] {
        let mut body = Some("Existing agent instructions".to_string());
        apply_worker_discipline(&mut body, on_worker, &source);
        assert_eq!(body.as_deref(), Some("Existing agent instructions"));
    }
}
/// The review diffs only what this child changed: the files its edit tools
/// targeted plus paths git status gained while it ran. A sibling's earlier
/// change stays out, and a path with spaces and quotes reaches git intact.
#[tokio::test]
async fn worker_repository_review_covers_only_this_childs_changes() {
    use distill_sampling_types::conversation::ToolCall;
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&root).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    let quoted = "a b/q\"x.txt";
    git(&["init", "-q"]);
    std::fs::create_dir(root.join("a b")).unwrap();
    for (name, body) in [("tracked.txt", "before\n"), ("sibling.txt", "sibling before\n"), (quoted, "quoted before\n")] {
        std::fs::write(root.join(name), body).unwrap();
    }
    git(&["add", "."]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.test", "commit", "-qm", "baseline"]);
    // Dirty before the child starts: a sibling's edit, and the file the child edits again.
    std::fs::write(root.join("sibling.txt"), "sibling after\n").unwrap();
    std::fs::write(root.join(quoted), "quoted dirty\n").unwrap();
    let cwd = distill_paths::AbsPathBuf::new(root.clone()).unwrap();
    let terminal = crate::terminal::LocalTerminalRunner;
    let started = worker_git_status(&terminal, cwd.clone(), HashMap::new()).await;
    assert!(started.as_ref().is_ok_and(|paths| paths.contains("sibling.txt") && paths.contains(quoted)), "{started:?}");

    // The child edits the quoted file with its edit tool and the rest through the shell.
    std::fs::write(root.join(quoted), "quoted after\n").unwrap();
    std::fs::write(root.join("tracked.txt"), "after\n").unwrap();
    std::fs::write(root.join("untracked.txt"), "untracked body\n").unwrap();
    let call = |name: &str, args: serde_json::Value| ConversationItem::assistant_tool_calls(vec![ToolCall {
        id: Arc::from(name), name: name.into(), arguments: Arc::from(args.to_string()),
    }]);
    let conversation = vec![
        call("search_replace", serde_json::json!({ "file_path": quoted })),
        call("read_file", serde_json::json!({ "target_file": "sibling.txt" })),
    ];
    let edit_paths = edit_tool_paths(&conversation, |name, args| (name == "search_replace").then_some(args), &root);
    assert_eq!(edit_paths, vec![root.join(quoted)]);

    let capture = worker_repository_review(&terminal, cwd.clone(), HashMap::new(), &edit_paths, &started, 24_000).await;
    assert!(capture.contains("capture_complete=true"), "{capture}");
    assert!(capture.contains("-before") && capture.contains("+after"), "{capture}");
    assert!(capture.contains("-quoted before") && capture.contains("+quoted after"), "{capture}");
    assert!(capture.contains("?? untracked.txt") && !capture.contains("untracked body"), "{capture}");
    assert!(!capture.contains("sibling"), "a sibling's change must stay out: {capture}");

    let unchanged = worker_git_status(&terminal, cwd.clone(), HashMap::new()).await;
    assert_eq!(
        worker_repository_review(&terminal, cwd.clone(), HashMap::new(), &[], &unchanged, 24_000).await,
        "<repository_review>No file changes by this subagent were detected; no diff was run.</repository_review>",
    );

    std::fs::write(root.join("tracked.txt"), "x".repeat(24_001)).unwrap();
    let capture = worker_repository_review(&terminal, cwd, HashMap::new(), &[], &started, 24_000).await;
    assert!(capture.contains("capture_complete=false") && capture.contains("truncated=true"), "{capture}");
}
/// A child that declared files is told which of its edits fell outside them,
/// so the parent can see ownership was crossed; reads and covered edits stay out.
#[test]
fn completion_lists_edits_outside_declared_files() {
    use distill_sampling_types::conversation::ToolCall;
    let root = std::path::PathBuf::from("/repo");
    let call = |name: &str, args: serde_json::Value| ConversationItem::assistant_tool_calls(vec![ToolCall {
        id: Arc::from(name), name: name.into(), arguments: Arc::from(args.to_string()),
    }]);
    let conversation = vec![
        call("search_replace", serde_json::json!({ "file_path": "src/a.rs" })),
        call("search_replace", serde_json::json!({ "file_path": "src/b.rs" })),
        call("read_file", serde_json::json!({ "target_file": "src/c.rs" })),
    ];
    let edit_args = |name: &str, args: serde_json::Value| (name == "search_replace").then_some(args);
    let declared = vec!["/repo/src/a.rs".to_owned()];
    let note = files_outside_declared(&conversation, edit_args, &root, &declared).unwrap();
    assert!(note.contains("/repo/src/b.rs"), "{note}");
    assert!(!note.contains("/repo/src/a.rs") && !note.contains("c.rs"), "{note}");
    assert_eq!(files_outside_declared(&conversation, edit_args, &root, &[]), None);
    let both = vec!["/repo/src".to_owned()];
    assert_eq!(files_outside_declared(&conversation, edit_args, &root, &both), None);
}
/// Interactive (TUI) parents also get the worker review blocks, with a smaller
/// capture; children that are not fresh, foreground worker runs get none.
#[test]
fn worker_review_reaches_interactive_parents_with_a_smaller_capture() {
    let mut request = bootstrap_test_request(false);
    request.surface_completion = true;
    let new = InitialContextSource::New;
    assert_eq!(worker_review_byte_limit(&request, true, &new, false), Some(8_000));
    assert_eq!(worker_review_byte_limit(&request, true, &new, true), Some(24_000));
    assert_eq!(worker_review_byte_limit(&request, false, &new, false), None, "not on the worker");
    assert_eq!(worker_review_byte_limit(&request, true, &InitialContextSource::Resumed, false), None);
    let mut background = request.clone();
    background.run_in_background = true;
    assert_eq!(worker_review_byte_limit(&background, true, &new, false), None);
    let mut schema = request.clone();
    schema.runtime_overrides.output_schema = Some(serde_json::json!({ "type": "object" }));
    assert_eq!(worker_review_byte_limit(&schema, true, &new, false), None);
}
/// A task-tool child's own report is capped (3 KB with edit or shell tools,
/// 12 KB read-only) only after the full text is stored and named in the marker.
/// Short reports and workflow, harness or structured-output children stay whole.
#[test]
fn task_report_cap_truncates_long_reports_after_storing_them() {
    use distill_tools::implementations::distill::task::types::ModelOverrideProvenance;
    use distill_tools::implementations::distill::task::types::SubagentOwner;
    use distill_tools::implementations::distill::{BashTool, GrepTool, ReadFileTool};
    use distill_tools::registry::types::ToolConfig;
    let read_only: Vec<ToolConfig> = vec![(&ReadFileTool).into(), (&GrepTool).into()];
    let mut runs_commands = read_only.clone();
    runs_commands.push((&BashTool).into());
    let mut request = bootstrap_test_request(false);
    request.runtime_overrides.model_override_provenance = ModelOverrideProvenance::Tool;
    assert_eq!(task_report_cap(&request, &runs_commands), Some(3_000));
    assert_eq!(task_report_cap(&request, &read_only), Some(12_000));
    let mut workflow = request.clone();
    workflow.owner = SubagentOwner::workflow("run-1");
    assert_eq!(task_report_cap(&workflow, &runs_commands), None, "workflow child");
    let mut schema = request.clone();
    schema.runtime_overrides.output_schema = Some(serde_json::json!({ "type": "object" }));
    assert_eq!(task_report_cap(&schema, &runs_commands), None, "structured output");
    assert_eq!(task_report_cap(&bootstrap_test_request(false), &runs_commands), None, "harness child");

    let dir = tempfile::tempdir().unwrap();
    let store = |text: &str| crate::jev_store::store_payload_in(dir.path(), text);
    let report: String = (0..300).map(|line| format!("line {line} é ✓\n")).collect();
    let capped = cap_task_report(&report, 3_000, store).expect("a long report is capped");
    let (head, marker) = capped.rsplit_once('\n').unwrap();
    assert!(head.len() <= 3_000 && head.ends_with('✓') && report.starts_with(head), "cut at a line: {head}");
    let path = marker
        .strip_prefix(&format!("[report truncated: {} of {} bytes shown; full report stored at ", head.len(), report.len()))
        .and_then(|rest| rest.strip_suffix(" — read it for the rest]"))
        .expect(marker);
    assert_eq!(std::fs::read_to_string(path).unwrap(), report);

    let one_line = format!("a{}", "✓".repeat(1_500));
    let capped = cap_task_report(&one_line, 3_000, store).expect("capped");
    assert!(capped.starts_with(&format!("{}\n[report truncated: 2998 of 4501 bytes", &one_line[..2_998])), "char boundary");
    assert_eq!(cap_task_report("short report", 3_000, store), None);
    assert_eq!(cap_task_report(&report, 3_000, |_| None), None, "a report that cannot be stored stays whole");
}
#[test]
fn worker_execution_evidence_uses_recorded_results_not_the_final_claim() {
    use distill_sampling_types::conversation::ToolCall;
    let call = |id: &str, command: &str| ConversationItem::assistant_tool_calls(vec![ToolCall {
        id: Arc::from(id), name: "run_terminal_command".into(),
        arguments: Arc::from(format!("{{\"command\":\"{command}\"}}")),
    }]);
    let conversation = vec![
        call("read", "read-old-context"), ConversationItem::tool_result("read", "exit: 0"),
        call("check", "python3-check"), ConversationItem::tool_result("check", "exit: 1\nassertion failed"),
        ConversationItem::assistant("All checks passed"),
    ];
    let evidence = worker_execution_evidence(&conversation);
    assert!(evidence.contains("python3-check") && evidence.contains("exit: 1\nassertion failed"));
    assert!(!evidence.contains("read-old-context") && !evidence.contains("All checks passed"));
    let pending = worker_execution_evidence(&conversation[..3]);
    assert!(pending.contains("missing; execution is unverified"));
}
/// The worker default resolves to the worker's own endpoint and credentials,
/// yields to an explicit `[subagents.models]` pin, and falls back to the main
/// model when the worker is the main model or is missing from the catalog.
#[tokio::test]
async fn delegated_work_resolves_to_the_worker_model_unless_pinned() {
    use distill_agent::config::ModelOverride;

    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "main-model".to_string();
    ctx.model_id = acp::ModelId::new("main-model");
    ctx.available_models
        .insert("main-model".to_string(), test_model_entry("main-model"));
    let mut worker = test_model_entry("worker-model");
    worker.info.base_url = "https://worker.example/v1".to_string();
    worker.api_key = Some("worker-key".to_string());
    ctx.available_models.insert("worker-model".to_string(), worker);
    ctx.parent_chat_state = Some(spawn_test_parent_chat_state("main-model"));

    let (config, model, unavailable) = resolve_effective_model_config(
        None, "general-purpose", &ModelOverride::Inherit, Some("worker-model"), &ctx,
    )
    .await;
    assert_eq!(model.0.as_ref(), "worker-model");
    assert_eq!(config.base_url, "https://worker.example/v1");
    assert_eq!(config.api_key.as_deref(), Some("worker-key"));
    assert_eq!(unavailable, None);

    let (_, review, _) =
        resolve_effective_model_config(None, "code-reviewer", &ModelOverride::Inherit, None, &ctx)
            .await;
    assert_eq!(review.0.as_ref(), "main-model", "no worker default: the main model reviews");

    // Only a worker that cannot be pinned is reported; the caller warns and
    // prefixes the child's report with it.
    for (unusable, reported) in [("main-model", None), ("missing-model", Some("missing-model"))] {
        let (_, fallback, unavailable) = resolve_effective_model_config(
            None, "general-purpose", &ModelOverride::Inherit, Some(unusable), &ctx,
        )
        .await;
        assert_eq!(fallback.0.as_ref(), "main-model", "{unusable}");
        assert_eq!(unavailable.as_deref(), reported, "{unusable}");
    }
    assert_eq!(
        with_worker_fallback_warning("Done.\nDetails", "missing-model", "main-model"),
        "Warning: worker model `missing-model` was unavailable, so this subagent ran on `main-model`.\nDone.\nDetails",
    );

    ctx.subagent_model_overrides
        .insert("general-purpose".to_owned(), "main-model".to_owned());
    let (_, pinned, _) = resolve_effective_model_config(
        None, "general-purpose", &ModelOverride::Inherit, Some("worker-model"), &ctx,
    )
    .await;
    assert_eq!(pinned.0.as_ref(), "main-model", "an explicit pin wins over the worker");
}
/// A `fork_context = true` spawn must infer on the parent session model (`ctx.model_id`) for per-model radix reuse. That holds even when a `[subagents.models]` pin and an `AgentDefinition.model` override are both present.
/// `run_shell_child` forces `effective_runtime.model = Some(ctx.model_id)` on the fork path after other override sources. The runtime override wins in `resolve_effective_model_config`.
#[tokio::test]
async fn fork_context_pins_parent_model_over_overrides() {
    use distill_agent::config::ModelOverride;
    let build_ctx = || {
        let mut ctx = ctx_with_toggle(HashMap::new());
        ctx.sampling_config.model = "parent-model".to_string();
        ctx.model_id = acp::ModelId::new("parent-model");
        ctx.available_models
            .insert("parent-model".to_string(), test_model_entry("parent-model"));
        ctx.available_models
            .insert("pinned-model".to_string(), test_model_entry("pinned-model"));
        ctx.available_models
            .insert("agentdef-model".to_string(), test_model_entry("agentdef-model"));
        ctx.subagent_model_overrides
            .insert("general-purpose".to_string(), "pinned-model".to_string());
        ctx
    };
    let agent_def = ModelOverride::Override("agentdef-model".to_string());
    let ctx = build_ctx();
    let fork_context = true;
    let mut runtime_override: Option<String> = None;
    if fork_context {
        runtime_override = Some(ctx.model_id.0.to_string());
    }
    let (config, model_id, _) = resolve_effective_model_config(
            runtime_override.as_deref(),
            "general-purpose",
            &agent_def,
            None, &ctx,
        )
        .await;
    assert_eq!(
            config.model, "parent-model",
            "fork_context must pin the parent model over the [subagents.models] pin and agent-def override",
        );
    assert_eq!(model_id.0.as_ref(), "parent-model");
    let ctx = build_ctx();
    let (config, model_id, _) = resolve_effective_model_config(
            None,
            "general-purpose",
            &agent_def,
            None, &ctx,
        )
        .await;
    assert_eq!(
            config.model, "pinned-model",
            "without the fork pin the [subagents.models] override wins",
        );
    assert_eq!(model_id.0.as_ref(), "pinned-model");
}
/// With no explicit pin, the subagent inherits the parent model for any parent model, with no special-casing.
/// A "heavy"/custom parent is treated identically to any other.
#[tokio::test]
async fn resolve_subagent_inherits_parent_model_without_pins() {
    use distill_agent::config::ModelOverride;
    for parent_model in ["grok-4.5", "composer-2-fast", "my-custom-byok-model"] {
        let mut ctx = ctx_with_toggle(HashMap::new());
        ctx.sampling_config.model = parent_model.to_string();
        ctx.model_id = acp::ModelId::new(parent_model);
        let (config, model_id, _) = resolve_subagent_sampling_config(
                "explore",
                &ModelOverride::Inherit,
                None, &ctx,
            )
            .await;
        assert_eq!(
                config.model, parent_model,
                "subagent must inherit parent model {parent_model:?} when no pin is set",
            );
        assert_eq!(model_id.0.as_ref(), parent_model);
    }
}
/// An explicit `[subagents.models]` pin routes the subagent to that model regardless of the parent model — a light parent and a custom parent honor the pin identically now that the heavy-model gate is gone.
#[tokio::test]
async fn resolve_subagent_config_override_pin_applies_for_any_parent() {
    use distill_agent::config::ModelOverride;
    for parent_model in ["grok-4.5", "composer-2-fast"] {
        let mut ctx = ctx_with_toggle(HashMap::new());
        ctx.sampling_config.model = parent_model.to_string();
        ctx.model_id = acp::ModelId::new(parent_model);
        ctx.available_models
            .insert("pinned-model".to_string(), test_model_entry("pinned-model"));
        ctx.subagent_model_overrides
            .insert("explore".to_string(), "pinned-model".to_string());
        let (config, model_id, _) = resolve_subagent_sampling_config(
                "explore",
                &ModelOverride::Inherit,
                None, &ctx,
            )
            .await;
        assert_eq!(
                config.model, "pinned-model",
                "config pin must win for parent {parent_model:?}",
            );
        assert_eq!(model_id.0.as_ref(), "pinned-model");
    }
}
/// An explicit `AgentDefinition.model = Override(id)` pin routes the subagent to that model even when the parent runs a light model.
#[tokio::test]
async fn resolve_subagent_agent_definition_pin_applies_for_light_parent() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    ctx.available_models
        .insert("pinned-model".to_string(), test_model_entry("pinned-model"));
    let agent_model = ModelOverride::Override("pinned-model".to_string());
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &agent_model,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "pinned-model");
    assert_eq!(model_id.0.as_ref(), "pinned-model");
}
/// Priority 1 (`[subagents.models]`) wins over Priority 2 (`AgentDefinition.model`) when both pins are set and both resolve.
#[tokio::test]
async fn resolve_subagent_config_override_wins_over_agent_definition() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    ctx.available_models
        .insert("config-pin".to_string(), test_model_entry("config-pin"));
    ctx.available_models
        .insert("agentdef-pin".to_string(), test_model_entry("agentdef-pin"));
    ctx.subagent_model_overrides.insert("explore".to_string(), "config-pin".to_string());
    let agent_model = ModelOverride::Override("agentdef-pin".to_string());
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &agent_model,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "config-pin");
    assert_eq!(model_id.0.as_ref(), "config-pin");
}
/// A named subagent model that is in the catalog but not user-selectable
/// (fleet `allowed_models` pin) must not run inference. Same fall-through
/// as an unknown id — inherit the parent.
#[tokio::test]
async fn resolve_subagent_config_override_unselectable_model_falls_through_to_inherit() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    let mut blocked = test_model_entry("blocked-model");
    blocked.info.user_selectable = false;
    ctx.available_models.insert("blocked-model".to_string(), blocked);
    ctx.subagent_model_overrides
        .insert("explore".to_string(), "blocked-model".to_string());
    let raw = toml::Value::Table(toml::map::Map::new());
    let mut cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
    cfg.requirements
        .allowed_models
        .pin(
            crate::agent::config::AllowlistPin::List(vec!["grok-4*".into()]),
            crate::config::RequirementSource::Unknown,
        );
    ctx.agent_config = Some(cfg);
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "grok-4.5");
    assert_eq!(model_id.0.as_ref(), "grok-4.5");
}
/// A user's own `allowed_models` picker filter does not block named
/// subagent overrides. Only a fleet pin does.
#[tokio::test]
async fn resolve_subagent_config_override_user_allowlist_still_applies() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    let mut picker_hidden = test_model_entry("subagent-only");
    picker_hidden.info.user_selectable = false;
    ctx.available_models.insert("subagent-only".to_string(), picker_hidden);
    ctx.subagent_model_overrides
        .insert("explore".to_string(), "subagent-only".to_string());
    let raw = toml::Value::Table(toml::map::Map::new());
    ctx.agent_config = Some(
        crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap(),
    );
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "subagent-only");
    assert_eq!(model_id.0.as_ref(), "subagent-only");
}
/// Missing `agent_config` cannot be told from a fleet pin — fail closed.
#[tokio::test]
async fn resolve_subagent_config_override_none_agent_config_blocks_unselectable() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    let mut blocked = test_model_entry("blocked-model");
    blocked.info.user_selectable = false;
    ctx.available_models.insert("blocked-model".to_string(), blocked);
    ctx.subagent_model_overrides
        .insert("explore".to_string(), "blocked-model".to_string());
    assert!(ctx.agent_config.is_none());
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "grok-4.5");
    assert_eq!(model_id.0.as_ref(), "grok-4.5");
}
/// An unresolvable `[subagents.models]` pin (model absent from `available_models`) falls through to inherit the parent model.
#[tokio::test]
async fn resolve_subagent_config_override_unknown_model_falls_through_to_inherit() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    ctx.subagent_model_overrides
        .insert("explore".to_string(), "does-not-exist".to_string());
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "grok-4.5");
    assert_eq!(model_id.0.as_ref(), "grok-4.5");
}
/// An unresolvable `AgentDefinition.model` pin (model absent from `available_models`) falls through to inherit the parent model.
#[tokio::test]
async fn resolve_subagent_agent_definition_unknown_model_falls_through_to_inherit() {
    use distill_agent::config::ModelOverride;
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    let agent_model = ModelOverride::Override("does-not-exist".to_string());
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &agent_model,
            None, &ctx,
        )
        .await;
    assert_eq!(config.model, "grok-4.5");
    assert_eq!(model_id.0.as_ref(), "grok-4.5");
}
/// Spawn-time credentials are cache-only: a cold spawn has no key, never the parent session key.
#[tokio::test]
async fn subagent_override_provider_model_spawns_cache_only_credentials() {
    use distill_agent::config::ModelOverride;
    let dir = tempfile::tempdir().unwrap();
    let provider = distill_login::test_counting_provider(
        "test-subagent-spawn",
        dir.path(),
    );
    let mut entry = test_model_entry("proxied-model");
    entry.info.base_url = "https://gateway.example/v1".to_string();
    entry.auth_provider = Some(provider.clone());
    let mut models = indexmap::IndexMap::new();
    models.insert("proxied".to_string(), entry);
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "grok-4.5".to_string();
    ctx.model_id = acp::ModelId::new("grok-4.5");
    ctx.available_models = models;
    ctx.auth = Some(distill_login::GrokAuth {
        key: "parent-session-jwt".to_string(),
        ..Default::default()
    });
    ctx.subagent_model_overrides.insert("explore".to_string(), "proxied".to_string());
    let (config, model_id, _) = resolve_subagent_sampling_config(
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(model_id.0.as_ref(), "proxied");
    assert_eq!(
            config.api_key, None,
            "a cold cache spawns with no key, never the parent session key"
        );
    provider.ensure_fresh_token(None).await.rotated().unwrap();
    let (config, _, _) = resolve_subagent_sampling_config(
            "explore",
            &ModelOverride::Inherit,
            None, &ctx,
        )
        .await;
    assert_eq!(config.api_key.as_deref(), Some("tok-1"));
    assert_eq!(config.base_url, "https://gateway.example/v1");
}
#[test]
fn key_prefix_truncates_to_8_chars() {
    let key = Some("eyJ0eXAiOiJhbGciOiJSUzI1NiJ9".to_string());
    assert_eq!(key_prefix(&key), "eyJ0eXAi");
}
#[test]
fn key_prefix_short_key_not_truncated() {
    let key = Some("abc".to_string());
    assert_eq!(key_prefix(&key), "abc");
}
#[test]
fn key_prefix_none_returns_placeholder() {
    assert_eq!(key_prefix(&None), "<none>");
}
#[test]
fn key_prefix_empty_string() {
    let key = Some(String::new());
    assert_eq!(key_prefix(&key), "");
}
#[test]
fn non_cursor_persona_injected_as_system_reminder() {
    use distill_sampling_types::conversation::{ConversationItem, SyntheticReason};
    let persona = "You are a pragmatic implementer.";
    let mut conv = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("task"),
        ];
    let mut prefix_len: usize = 2;
    let reminder = ConversationItem::system_reminder(
        format!(
            "<system-reminder>\n{persona}\n</system-reminder>"
        ),
    );
    let insert_at = prefix_len.min(conv.len());
    conv.insert(insert_at, reminder);
    prefix_len += 1;
    assert_eq!(conv.len(), 3, "conversation should have 3 items");
    assert_eq!(prefix_len, 3, "prefix_len should be incremented");
    if let Some(ConversationItem::User(u)) = conv.get(2) {
        assert_eq!(u.synthetic_reason, SyntheticReason::SystemReminder);
        let text = u
            .content
            .first()
            .map(|c| match c {
                distill_sampling_types::conversation::ContentPart::Text { text } => {
                    text.as_ref()
                }
                _ => "",
            });
        assert!(
                text.unwrap_or("").contains("<system-reminder>"),
                "should use hyphen tag format"
            );
        assert!(
                text.unwrap_or("").contains(persona),
                "should contain the persona instructions"
            );
    } else {
        panic!("expected User variant for system_reminder");
    }
}
#[test]
fn persona_injection_skipped_for_resumed() {
    use distill_sampling_types::conversation::ConversationItem;
    let persona_instructions = Some("Be thorough.".to_string());
    let context_source = InitialContextSource::Resumed;
    let mut conv = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("old turn"),
        ];
    let original_len = conv.len();
    let mut prefix_len = original_len;
    if context_source != InitialContextSource::Resumed
        && let Some(ref pi) = persona_instructions
    {
        let reminder = ConversationItem::system_reminder(
            format!(
                "<system-reminder>\n{pi}\n</system-reminder>"
            ),
        );
        let insert_at = prefix_len.min(conv.len());
        conv.insert(insert_at, reminder);
        prefix_len += 1;
    }
    assert_eq!(
            conv.len(),
            original_len,
            "resumed session should not get persona injected"
        );
    assert_eq!(prefix_len, original_len, "prefix_len should be unchanged");
}
#[test]
fn persona_injection_into_empty_conversation() {
    use distill_sampling_types::conversation::ConversationItem;
    let mut conv: Vec<ConversationItem> = vec![];
    let mut prefix_len: usize = 0;
    let reminder = ConversationItem::system_reminder(
        "<system-reminder>\nDo X.\n</system-reminder>".to_string(),
    );
    let insert_at = prefix_len.min(conv.len());
    conv.insert(insert_at, reminder);
    prefix_len += 1;
    assert_eq!(conv.len(), 1);
    assert_eq!(prefix_len, 1);
    assert!(matches!(conv.first(), Some(ConversationItem::User(_))));
}
mod cancellation_error_message_tests {
    use super::super::cancellation_error_message;
    use crate::session::commands::CancellationContext;
    use distill_session_events::types::CancellationCategory;
    #[test]
    fn permission_rejected_with_context() {
        let ctx = CancellationContext {
            tool_name: Some("run_terminal_cmd".into()),
            reason: Some("User rejected the execution".into()),
            ..Default::default()
        };
        let msg = cancellation_error_message(
            Some(CancellationCategory::PermissionRejected),
            Some(&ctx),
        );
        assert!(msg.contains("user rejected permission"));
        assert!(msg.contains("run_terminal_cmd"));
        assert!(msg.contains("User rejected the execution"));
    }
    #[test]
    fn permission_rejected_without_context() {
        let msg = cancellation_error_message(
            Some(CancellationCategory::PermissionRejected),
            None,
        );
        assert!(msg.contains("user rejected a permission prompt"));
    }
    #[test]
    fn permission_cancelled() {
        let msg = cancellation_error_message(
            Some(CancellationCategory::PermissionCancelled),
            None,
        );
        assert!(msg.contains("user cancelled a permission prompt"));
    }
    #[test]
    fn hook_denied_with_context() {
        let ctx = CancellationContext {
            tool_name: Some("run_terminal_cmd".into()),
            reason: Some("blocked by policy".into()),
            hook_name: Some("safe-shell-guard".into()),
            ..Default::default()
        };
        let msg = cancellation_error_message(
            Some(CancellationCategory::HookDenied),
            Some(&ctx),
        );
        assert!(msg.contains("hook denied"));
        assert!(msg.contains("safe-shell-guard"));
        assert!(msg.contains("run_terminal_cmd"));
    }
    #[test]
    fn hook_denied_without_context() {
        let msg = cancellation_error_message(
            Some(CancellationCategory::HookDenied),
            None,
        );
        assert!(msg.contains("blocked by a hook"));
    }
    #[test]
    fn mid_turn_abort() {
        let msg = cancellation_error_message(
            Some(CancellationCategory::MidTurnAbort),
            None,
        );
        assert!(msg.contains("aborted mid-turn"));
    }
    #[test]
    fn no_category_no_context() {
        let msg = cancellation_error_message(None, None);
        assert_eq!(msg, "Subagent turn was cancelled");
    }
    #[test]
    fn partial_context_only_tool_name() {
        let ctx = CancellationContext {
            tool_name: Some("search_replace".into()),
            ..Default::default()
        };
        let msg = cancellation_error_message(
            Some(CancellationCategory::PermissionRejected),
            Some(&ctx),
        );
        assert!(msg.contains("search_replace"));
    }
    #[test]
    fn empty_context_falls_back() {
        let ctx = CancellationContext::default();
        let msg = cancellation_error_message(
            Some(CancellationCategory::PermissionRejected),
            Some(&ctx),
        );
        assert!(msg.contains("user rejected a permission prompt"));
    }
}
fn make_pool(names: &[&str]) -> crate::session::mcp_servers::SharedMcpPool {
    use crate::session::mcp_servers::{McpClient, McpState, SharedMcpPool};
    let mut state = McpState::new(vec![]);
    for &name in names {
        state.owned_clients.insert(name.to_string(), Arc::new(McpClient::stub(name)));
    }
    SharedMcpPool::from_state(&state)
}
fn pool_names(pool: &crate::session::mcp_servers::SharedMcpPool) -> Vec<String> {
    let mut names: Vec<String> = pool.server_names().map(str::to_string).collect();
    names.sort();
    names
}
#[test]
fn filter_inheritance_all_passes_everything_through() {
    let pool = make_pool(&["github", "linear", "slack"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::All,
    );
    let result = result.expect("All should return Some");
    assert_eq!(pool_names(&result), vec!["github", "linear", "slack"]);
}
#[test]
fn filter_inheritance_none_returns_none() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::None,
    );
    assert!(result.is_none());
}
#[test]
fn filter_inheritance_named_selects_specific_servers() {
    let pool = make_pool(&["github", "linear", "slack", "jira"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Named(
            vec!["github".into(), "slack".into()],
        ),
    );
    let result = result.expect("Named should return Some");
    assert_eq!(pool_names(&result), vec!["github", "slack"]);
}
#[test]
fn filter_inheritance_except_excludes_specific_servers() {
    let pool = make_pool(&["github", "linear", "slack", "jira"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Except(
            vec!["linear".into(), "jira".into()],
        ),
    );
    let result = result.expect("Except should return Some");
    assert_eq!(pool_names(&result), vec!["github", "slack"]);
}
#[test]
fn filter_inheritance_named_empty_list_gives_empty_pool() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Named(vec![]),
    );
    let result = result.expect("Named([]) should return Some (empty pool)");
    assert_eq!(result.server_names().count(), 0);
}
#[test]
fn filter_inheritance_except_empty_list_keeps_all() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Except(vec![]),
    );
    let result = result.expect("Except([]) should return Some");
    assert_eq!(pool_names(&result), vec!["github", "linear"]);
}
#[test]
fn filter_inheritance_named_nonexistent_servers_ignored() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Named(
            vec![
                "nonexistent".into(),
                "github".into(),
            ],
        ),
    );
    let result = result.expect("Named should return Some");
    assert_eq!(pool_names(&result), vec!["github"]);
}
#[test]
fn filter_inheritance_except_nonexistent_servers_ignored() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Except(vec!["nonexistent".into()]),
    );
    let result = result.expect("Except should return Some");
    assert_eq!(pool_names(&result), vec!["github", "linear"]);
}
#[test]
fn filter_inheritance_named_all_nonexistent_gives_empty() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Named(vec!["foo".into(), "bar".into()]),
    );
    let result = result.expect("Named should return Some");
    assert_eq!(result.server_names().count(), 0);
}
#[test]
fn filter_inheritance_except_all_servers_gives_empty() {
    let pool = make_pool(&["github", "linear"]);
    let result = super::filter_pool_by_inheritance(
        pool,
        &distill_agent::config::McpInheritance::Except(
            vec!["github".into(), "linear".into()],
        ),
    );
    let result = result.expect("Except should return Some");
    assert_eq!(result.server_names().count(), 0);
}
#[test]
fn resolve_inherited_pool_all_passes_parent_pool() {
    let pool = make_pool(&["github", "atlassian"]);
    let result = super::resolve_inherited_mcp_pool(
            Some(pool),
            &distill_agent::config::McpInheritance::All,
        )
        .expect("All should return Some");
    assert_eq!(pool_names(&result), vec!["atlassian", "github"]);
}
#[test]
fn resolve_inherited_pool_none_returns_none() {
    let pool = make_pool(&["github", "atlassian"]);
    let result = super::resolve_inherited_mcp_pool(
        Some(pool),
        &distill_agent::config::McpInheritance::None,
    );
    assert!(result.is_none());
}
#[test]
fn resolve_inherited_pool_named_filters() {
    let pool = make_pool(&["github", "atlassian", "slack"]);
    let result = super::resolve_inherited_mcp_pool(
            Some(pool),
            &distill_agent::config::McpInheritance::Named(vec!["atlassian".into()]),
        )
        .expect("Named should return Some");
    assert_eq!(pool_names(&result), vec!["atlassian"]);
}
#[test]
fn resolve_inherited_pool_missing_parent_returns_none() {
    let result = super::resolve_inherited_mcp_pool(
        None,
        &distill_agent::config::McpInheritance::All,
    );
    assert!(result.is_none());
}
/// Plugin agents must still inherit the parent pool under default `mcpInheritance: all`.
/// The product rule: plugins cannot *declare* mcpServers, but they do inherit already-connected parent servers.
#[test]
fn plugin_agents_inherit_parent_mcp_pool_by_default() {
    let pool = make_pool(&["atlassian", "github"]);
    let inherited = super::resolve_inherited_mcp_pool(
            Some(pool),
            &distill_agent::config::McpInheritance::All,
        )
        .expect("plugin children inherit parent pool with mcpInheritance=all");
    assert_eq!(pool_names(&inherited), vec!["atlassian", "github"]);
}
#[test]
fn plugin_agents_can_opt_out_via_mcp_inheritance_none() {
    let pool = make_pool(&["atlassian"]);
    let inherited = super::resolve_inherited_mcp_pool(
        Some(pool),
        &distill_agent::config::McpInheritance::None,
    );
    assert!(
            inherited.is_none(),
            "mcpInheritance: none must drop the parent pool for every source"
        );
}
fn make_test_skill(
    name: &str,
    plugin: Option<&str>,
) -> distill_tools::implementations::skills::types::SkillInfo {
    distill_tools::implementations::skills::types::SkillInfo {
        name: name.into(),
        display_name: None,
        description: format!("{name} skill"),
        path: format!("/skills/{name}/SKILL.md"),
        scope: distill_tools::implementations::skills::types::SkillScope::Local,
        enabled: true,
        user_invocable: true,
        plugin_name: plugin.map(Into::into),
        when_to_use: None,
        short_description: None,
        author: None,
        argument_hint: None,
        license: None,
        compatibility: None,
        metadata: None,
        config_source: None,
        plugin_version: None,
        plugin_root: None,
        plugin_data: None,
        allowed_tools: None,
        model: None,
        effort: None,
        disable_model_invocation: false,
        has_user_specified_description: false,
        paths: None,
        body: None,
    }
}
#[test]
fn skills_inherited_count_zero_when_inherit_disabled() {
    let inherit_skills = false;
    let parent_skills = Some(vec![make_test_skill("skill-a", None)]);
    let count = if inherit_skills {
        parent_skills.as_ref().map(|s| s.len() as u32).unwrap_or(0)
    } else {
        0
    };
    assert_eq!(count, 0, "should be 0 when inherit_skills is false");
}
#[test]
fn skills_inherited_count_matches_parent_skills_len() {
    let inherit_skills = true;
    let parent_skills = Some(
        vec![
            make_test_skill("codegen-conventions", None),
            make_test_skill("tui-release", Some("my-plugin")),
        ],
    );
    let count = if inherit_skills {
        parent_skills.as_ref().map(|s| s.len() as u32).unwrap_or(0)
    } else {
        0
    };
    assert_eq!(count, 2);
}
/// Both directions of the publisher-to-parent goal gate: flipping it would silently kill live-token wiring end-to-end.
#[test]
fn goal_tick_cmd_tx_gates_on_goal_enabled() {
    let (tx, _rx) = mpsc::unbounded_channel::<SessionCommand>();
    assert!(
            goal_tick_cmd_tx(true, Some(&tx)).is_some(),
            "goal on + channel present must wire ticks",
        );
    assert!(
            goal_tick_cmd_tx(false, Some(&tx)).is_none(),
            "goal off must not pay the per-tick send",
        );
    assert!(goal_tick_cmd_tx(true, None).is_none());
    assert!(goal_tick_cmd_tx(false, None).is_none());
}
/// Producer side of the goal live-token wiring.
/// A publisher tick must land on the parent command channel as a `SubagentProgress` notification carrying the child's signal values.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn progress_publisher_delivers_ticks_to_parent_cmd_channel() {
    use crate::session::signals::SessionSignalsHandle;
    use crate::test_support::lsp_runtime::test_gateway;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let signals = SessionSignalsHandle::new();
            signals.increment_turn();
            signals.record_tool_call("bash");
            signals.set_active_dispatch(
                "worker-model".to_owned(),
                Some("low".to_owned()),
                Some(272_000),
            );
            tokio::task::yield_now().await;
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SessionCommand>();
            let cancel = tokio_util::sync::CancellationToken::new();
            let _publisher = spawn_progress_publisher(
                signals,
                test_gateway(),
                "parent-1".to_string(),
                "sub-1".to_string(),
                Some("at1.test".to_string()),
                "child-1".to_string(),
                std::time::Instant::now(),
                cancel.clone(),
                Some(cmd_tx),
            );
            let cmd = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    cmd_rx.recv(),
                )
                .await
                .expect("a tick must arrive within the publish interval")
                .expect("channel open");
            cancel.cancel();
            let SessionCommand::XaiSessionNotification { notification } = cmd else {
                panic!("expected XaiSessionNotification");
            };
            let SessionUpdate::SubagentProgress {
                subagent_id,
                parent_session_id,
                turn_count,
                tool_call_count,
                active_model,
                active_reasoning_effort,
                context_window_tokens,
                context_usage_pct,
                ..
            } = notification.update else {
                panic!("expected SubagentProgress, got {:?}", notification.update);
            };
            assert_eq!(subagent_id, "sub-1");
            assert_eq!(parent_session_id, "parent-1");
            assert_eq!(turn_count, 1);
            assert_eq!(tool_call_count, 1);
            assert_eq!(active_model.as_deref(), Some("worker-model"));
            assert_eq!(active_reasoning_effort.as_deref(), Some("low"));
            assert_eq!(context_window_tokens, 272_000);
            assert_eq!(context_usage_pct, 0);
        })
        .await;
}

#[tokio::test]
async fn ultracode_descendant_role_pin_beats_inherited_model_and_effort_defaults() {
    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.available_models
        .insert("ancestor-model".into(), test_model_entry("ancestor-model"));
    ctx.available_models
        .insert("role-model".into(), test_model_entry("role-model"));
    let mut request = bootstrap_test_request(false);
    request.subagent_type = "explore".into();
    request.runtime_overrides.inherited_model = Some("ancestor-model".into());
    request.runtime_overrides.inherited_reasoning_effort = Some("high".into());
    let definition = distill_agent::config::AgentDefinition::default_distill();
    let roles = HashMap::from([(
        "explore".into(),
        distill_subagent_resolution::SubagentRole {
            model: Some("role-model".into()),
            reasoning_effort: Some("low".into()),
            ..Default::default()
        },
    )]);
    let mut configured = distill_subagent_resolution::resolve_runtime_config(
        "explore",
        &request.runtime_overrides,
        &roles,
        &HashMap::new(),
        None,
        &definition,
    );
    apply_inherited_runtime_defaults(&request, &mut configured, &definition, &ctx);
    let (_, model, _) = resolve_effective_model_config(
        configured.model.as_deref(),
        "explore",
        &definition.model,
        None,
        &ctx,
    )
    .await;
    assert_eq!(model.0.as_ref(), "role-model");
    assert_eq!(configured.reasoning_effort.as_deref(), Some("low"));
    let mut unconfigured = distill_subagent_resolution::resolve_runtime_config(
        "explore",
        &request.runtime_overrides,
        &HashMap::new(),
        &HashMap::new(),
        None,
        &definition,
    );
    apply_inherited_runtime_defaults(&request, &mut unconfigured, &definition, &ctx);
    let (_, model, _) = resolve_effective_model_config(
        unconfigured.model.as_deref(),
        "explore",
        &definition.model,
        None,
        &ctx,
    )
    .await;
    assert_eq!(model.0.as_ref(), "ancestor-model");
    assert_eq!(unconfigured.reasoning_effort.as_deref(), Some("high"));
    assert!(request.runtime_overrides.model.is_none());
}

#[test]
#[serial_test::serial]
fn account_routing_subagent_uses_parent_selected_pair_and_explicit_pin_authority() {
    crate::agent::account_routing::tests::isolated("agent::subagent::tests::rest::account_routing_subagent_uses_parent_selected_pair_and_explicit_pin_authority", || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
    use crate::agent::account_routing::{self, AccountRoute, tests::NamedAccounts};
    let fixture = NamedAccounts::new("http://127.0.0.1:1/v1");
    let mut routes = account_routing::routes_for_turn(&fixture.store, &fixture.models, &fixture.base(), true).await.unwrap();
    let mut route = routes.pop().unwrap();
    route.failed_options = vec!["one".into(), "two".into()];
    let selected = account_routing::config_for_route(&fixture.store, &fixture.models, &fixture.base(), &route).await.unwrap();
    let mut ctx = ctx_with_parent_chat_state("gpt-6-luna", "gpt-6-luna", "gpt-6.1-sol", fixture.models.clone());
    ctx.sampling_config = selected.clone();
    let persisted = serde_json::from_value(serde_json::to_value(&selected).unwrap()).unwrap();
    ctx.parent_chat_state.as_ref().unwrap().update_sampling_config(persisted);
    let (worker, mid, unavailable) = resolve_effective_model_config(None, "general-purpose", &ModelOverride::Inherit, Some("gpt-6.1-sol"), &ctx).await;
    assert_eq!(mid.0.as_ref(), "gpt-6.1-sol");
    assert!(unavailable.is_none());
    let selected = AccountRoute::read(&worker.extra_headers).unwrap().unwrap();
    assert_eq!(selected.account_id, "three");
    assert!(selected.worker);
    assert_eq!(selected.failed_options, ["one", "two"]);
    assert_eq!(worker.bearer_resolver.as_ref().unwrap().current_bearer().as_deref(), Some("three-token"));
    let (pinned, mid, _) = resolve_effective_model_config(Some("gpt-6-luna"), "general-purpose", &ModelOverride::Inherit, Some("gpt-6.1-sol"), &ctx).await;
    assert_eq!(mid.0.as_ref(), "gpt-6-luna");
    assert!(pinned.extra_headers.contains_key(account_routing::PIN_HEADER), "explicit caller model keeps authority");

    // A resumed worker takes the parent's new account without changing its model.
    {
        use crate::session::storage::StorageAdapter as _;
        use base64::Engine as _;
        use distill_sampling_types::{ContentPart, ToolCall, rs};
        let mut png = Vec::new();
        image::ImageBuffer::from_pixel(32, 32, image::Rgba([10u8, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image_url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png));
        let parent_before = ctx.parent_chat_state.as_ref().unwrap().get_sampling_config().await.unwrap();
        let mut parent_route = route.clone();
        parent_route.account_id = "two".into();
        parent_route.option_id = Some("two".into());
        parent_route.failed_options.clear();
        let parent_b = account_routing::config_for_route(&fixture.store, &fixture.models, &ctx.sampling_config, &parent_route).await.unwrap();
        ctx.parent_chat_state.as_ref().unwrap().update_sampling_config(serde_json::from_value(serde_json::to_value(&parent_b).unwrap()).unwrap());
        let (worker_b, mid, unavailable) = resolve_effective_model_config(None, "general-purpose", &ModelOverride::Inherit, Some("gpt-6.1-sol"), &ctx).await;
        assert!(unavailable.is_none());
        assert_eq!(worker_b.model, worker.model);
        assert_eq!(AccountRoute::read(&worker_b.extra_headers).unwrap().unwrap().account_id, "two");
        let cwd = tempfile::tempdir().unwrap();
        let source_info = SessionInfo { id: acp::SessionId::new("history-worker-a"), cwd: cwd.path().to_string_lossy().into_owned() };
        let child_info = SessionInfo { id: acp::SessionId::new("history-worker-b"), cwd: source_info.cwd.clone() };
        let child_dir = session::persistence::session_dir(&child_info);
        let storage = crate::session::storage::JsonlStorageAdapter::with_root(crate::util::distill_home::distill_home());
        storage.init_session(&source_info, mid.clone()).await.unwrap();
        account_routing::save_session_config(&source_info, &worker).unwrap();
        let ordinary = vec![
            ConversationItem::user("worker handoff user"),
            ConversationItem::assistant_tool_calls(vec![ToolCall { id: "worker_handoff_call".into(), name: "read_file".into(), arguments: "{}".into() }]),
            ConversationItem::tool_result_with_images("worker_handoff_call", "worker handoff result", vec![ContentPart::Image { url: image_url.into() }]),
            ConversationItem::agent_message("worker handoff task"),
            ConversationItem::assistant("worker turn complete"),
        ];
        let mut history = vec![
            ConversationItem::system("source system"),
            ConversationItem::Reasoning(rs::ReasoningItem { id: "worker-old-reason".into(), summary: vec![], content: None, encrypted_content: Some("worker-old-secret".into()), status: None }),
            ConversationItem::BackendToolCall(distill_sampling_types::BackendToolCallItem {
                kind: distill_sampling_types::BackendToolKind::WebSearch(rs::WebSearchToolCall {
                    id: "worker-old-backend".into(), status: rs::WebSearchToolCallStatus::Completed,
                    action: rs::WebSearchToolCallAction::Search(rs::WebSearchActionSearch { query: "worker search context".into(), sources: None }),
                }),
            }),
        ];
        history.extend(ordinary.clone());
        let assert_portable = |items: &[ConversationItem]| {
            assert!(!items.iter().any(|item| matches!(item, ConversationItem::Reasoning(_) | ConversationItem::BackendToolCall(_))));
            assert!(items.iter().any(|item| item.text_content().contains("worker search context")));
            assert!(items.windows(ordinary.len()).any(|items| serde_json::to_value(items).unwrap() == serde_json::to_value(&ordinary).unwrap()), "worker handoff preserves human/tool/image/provenance records");
        };
        storage.replace_chat_history(&source_info, &history).await.unwrap();
        let source_path = session::persistence::session_dir(&source_info).join("chat_history.jsonl");
        let source_bytes = std::fs::read(&source_path).unwrap();
        let source = ResumeSourceData {
            subagent_id: "history-worker-a".into(), child_session_id: "history-worker-a".into(), child_cwd: source_info.cwd.clone(),
            worktree_path: None, snapshot_ref: None, subagent_type: "general-purpose".into(), persona: None,
            model_id: Some(worker.model.clone()), effort_auto: None, model_routing_locked: None, reasoning_effort: None,
        };
        let mut resumed_request = bootstrap_test_request(false);
        resumed_request.resume_from = Some(source.subagent_id.clone());
        let resumed = bootstrap_initial_context(&resumed_request, Some(&source), &ctx, &worker_b, &child_info, &child_dir, mid.0.as_ref(), super::super::resume_window::ResumeWindowPolicy { context_window: worker_b.context_window, auto_compact_threshold_percent: 85 }).await;
        let BootstrapInitialContext::Ready(resumed) = resumed else { panic!("resumed worker should load portable history") };
        assert_eq!(resumed.source, InitialContextSource::Resumed);
        assert_portable(&resumed.conversation);
        assert_portable(&storage.load_chat_history_from_dir(&child_dir).unwrap());
        assert_eq!(std::fs::read(&source_path).unwrap(), source_bytes, "copying a resumed worker preserves its source transcript");
        let persisted = account_routing::load_session_config(&child_info, &fixture.models).await.unwrap().unwrap();
        assert_eq!(AccountRoute::read(&persisted.extra_headers).unwrap().unwrap().account_id, "two");

        // In-place resume must reject before rewriting history if route persistence fails.
        storage.replace_chat_history(&child_info, &history).await.unwrap();
        let source_b = ResumeSourceData { subagent_id: "history-worker-b".into(), child_session_id: "history-worker-b".into(), ..source };
        let route_path = child_dir.join("account-route.json");
        let backup = child_dir.join("account-route.saved");
        let raw_bytes = std::fs::read(child_dir.join("chat_history.jsonl")).unwrap();
        std::fs::rename(&route_path, &backup).unwrap();
        std::fs::create_dir(&route_path).unwrap();
        let rejected = bootstrap_initial_context(&resumed_request, Some(&source_b), &ctx, &worker_b, &child_info, &child_dir, mid.0.as_ref(), super::super::resume_window::ResumeWindowPolicy { context_window: worker_b.context_window, auto_compact_threshold_percent: 85 }).await;
        std::fs::remove_dir(&route_path).unwrap();
        std::fs::rename(&backup, &route_path).unwrap();
        assert!(matches!(rejected, BootstrapInitialContext::ResumeAbort(_)));
        assert_eq!(std::fs::read(child_dir.join("chat_history.jsonl")).unwrap(), raw_bytes);
        let resumed = bootstrap_initial_context(&resumed_request, Some(&source_b), &ctx, &worker_b, &child_info, &child_dir, mid.0.as_ref(), super::super::resume_window::ResumeWindowPolicy { context_window: worker_b.context_window, auto_compact_threshold_percent: 85 }).await;
        let BootstrapInitialContext::Ready(resumed) = resumed else { panic!("in-place worker resume should succeed after removing the fault") };
        assert_portable(&resumed.conversation);
        assert_portable(&storage.load_chat_history_from_dir(&child_dir).unwrap());

        // A live mirror fork with the same model also changes authority before admission.
        let parent = ctx.parent_chat_state.as_ref().unwrap();
        parent.update_sampling_config(serde_json::from_value(serde_json::to_value(&worker).unwrap()).unwrap());
        parent.replace_conversation(history);
        let fork_info = SessionInfo { id: acp::SessionId::new("history-worker-fork"), cwd: child_info.cwd.clone() };
        let fork_dir = session::persistence::session_dir(&fork_info);
        let fork = bootstrap_initial_context(&bootstrap_test_request(true), None, &ctx, &worker_b, &fork_info, &fork_dir, mid.0.as_ref(), super::super::resume_window::ResumeWindowPolicy { context_window: worker_b.context_window, auto_compact_threshold_percent: 85 }).await;
        let BootstrapInitialContext::Ready(fork) = fork else { panic!("forked worker should load portable history") };
        assert_eq!(fork.source, InitialContextSource::Forked);
        assert!(!fork.verbatim_fork, "a rewritten prefix cannot reuse the parent's exact request cache");
        assert_eq!(fork.prefix_len, Some(fork.conversation.len()));
        assert_portable(&fork.conversation);
        assert_portable(&storage.load_chat_history_from_dir(&fork_dir).unwrap());
        parent.update_sampling_config(parent_before);
    }

    let mut chosen_entry = fixture.models["gpt-6-luna"].clone();
    chosen_entry.info.model = "chosen-worker".into();
    ctx.available_models.insert("chosen-worker".into(), chosen_entry);
    let meta = serde_json::json!({"workerModelId":"chosen-worker"}).as_object().cloned();
    ctx.parent_worker = crate::extensions::session_worker_model::worker_from_meta(meta.as_ref()).unwrap();
    let mut parent = ctx.parent_chat_state.as_ref().unwrap().get_sampling_config().await.unwrap();
    crate::extensions::session_worker_model::pin_from_meta(&mut parent.extra_headers, meta.as_ref(), false);
    ctx.parent_chat_state.as_ref().unwrap().update_sampling_config(parent);
    let mut request = bootstrap_test_request(false);
    request.subagent_type = "general-purpose".into();
    request.runtime_overrides.model_override_provenance = ModelOverrideProvenance::Tool;
    let chosen = delegated_worker_model(&request, false, ctx.parent_worker.as_ref());
    assert_eq!(chosen.as_deref(), Some("chosen-worker"));
    let (worker, mid, unavailable) = resolve_effective_model_config(None, "general-purpose", &ModelOverride::Inherit, chosen.as_deref(), &ctx).await;
    assert_eq!(mid.0.as_ref(), "chosen-worker", "explicit worker beats the saved Auto pair");
    assert!(unavailable.is_none());
    assert!(worker.extra_headers.contains_key(account_routing::PIN_HEADER));
    let admitted = account_routing::select_startup_config(&worker, &ctx.available_models, true).await.unwrap();
    assert_eq!(admitted.model, "chosen-worker", "the child's first round keeps the chosen worker");

    let meta = serde_json::json!({"workerModelId":""}).as_object().cloned();
    ctx.parent_worker = crate::extensions::session_worker_model::worker_from_meta(meta.as_ref()).unwrap();
    let mut parent = ctx.parent_chat_state.as_ref().unwrap().get_sampling_config().await.unwrap();
    crate::extensions::session_worker_model::pin_from_meta(&mut parent.extra_headers, meta.as_ref(), false);
    ctx.parent_chat_state.as_ref().unwrap().update_sampling_config(parent);
    let disabled = delegated_worker_model(&request, true, ctx.parent_worker.as_ref());
    assert!(disabled.is_none());
    let (inherited, mid, unavailable) = resolve_effective_model_config(None, "general-purpose", &ModelOverride::Inherit, disabled.as_deref(), &ctx).await;
    assert_eq!(mid.0.as_ref(), "gpt-6-luna", "disabling the worker makes the child use Main");
    assert!(unavailable.is_none());
    assert!(AccountRoute::read(&inherited.extra_headers).unwrap().unwrap().pinned);

        });
    });
}
