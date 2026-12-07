// Modified for Distill by Samuel Fajreldines, 2026.
//! Data and channel types for subagent coordination.
//!
//! Request data is deliberately separate from command reply envelopes. The
//! shared coordinator actor owns every reply sender and every lifecycle
//! transition; child runners receive only plain request data.
//!
//! ## Resource types
//!
//! The primary resource injected into every session's `Resources`:
//!
//! - `SubagentBackendResource` — wraps an `Arc<dyn SubagentBackend>` that
//!   abstracts spawn/query/cancel (see [`super::backend`])
//! - `SubagentDepthCounter` — current nesting depth
//! - `MaxSubagentDepth` — configured max nesting depth
//! - `SessionIdResource` — carries the current session ID for parent scoping
//! - `TaskModelValidator` — validates explicit model slugs before background spawn
//!
//! All coordinator messages are funnelled through a single
//! `SubagentEventSender` / `SubagentEvent` enum channel.

use std::sync::Arc;

use distill_tool_types::{SubagentCapabilityMode, SubagentIsolationMode, WaitMode};
use educe::Educe;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::register_resource;

pub use super::active_message::{
    ActiveAgentMessage, ActiveAgentMessageDelivery, ActiveAgentMessageOperation,
    ActiveAgentMessageOutcome, ActiveAgentMessageQuotaKind, ActiveAgentMessageRequest,
    ActiveAgentMessageSource, ActiveMessageRoute, ActiveMessageSenderContext, ActiveMessageTarget,
    AgentAddress, MAX_ACTIVE_AGENT_MESSAGE_BYTES, SubagentActiveMessageRequest,
};
pub use super::agent_message_sender::{
    AgentMessageHolder, AgentMessageSender, AgentMessageSenderResource,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SubagentOwner {
    #[default]
    Task,
    Workflow {
        run_id: String,
    },
}

impl SubagentOwner {
    pub fn workflow(run_id: impl Into<String>) -> Self {
        Self::Workflow {
            run_id: run_id.into(),
        }
    }

    pub fn workflow_run_id(&self) -> Option<&str> {
        match self {
            Self::Task => None,
            Self::Workflow { run_id } => Some(run_id),
        }
    }

    pub fn is_workflow(&self) -> bool {
        matches!(self, Self::Workflow { .. })
    }
}

// Request / Response

/// Plain spawn request emitted by `TaskTool`.
#[derive(Debug, Clone)]
pub struct SubagentRequest {
    /// Local agent identity (UUIDv7). Model-facing as `subagent_id` and used as the child session ID.
    pub id: String,
    pub prompt: String,
    pub description: String,
    pub subagent_type: String,
    pub parent_session_id: String,
    /// Parent turn/prompt ID that launched this subagent. Used to cancel only the subagents spawned
    /// by the currently-cancelled turn, without affecting background subagents from earlier turns.
    pub parent_prompt_id: Option<String>,
    /// Resume from a previously completed subagent's conversation.
    /// Inherits raw transcript, tool state, and model. System prompt is
    /// freshly rendered.
    pub resume_from: Option<String>,
    /// Explicit working directory for the child session.
    /// Validated at spawn time by the injected child runner.
    pub cwd: Option<String>,
    /// Runtime overrides for the child agent.
    pub runtime_overrides: SubagentRuntimeOverrides,
    /// Whether this subagent was launched with `run_in_background: true`. Controls immediate handle delivery and completion surfacing. A background
    /// child still auto-surfaces its completion to the model (buffered reminder / auto-wake) when `surface_completion` is set — background does not
    /// mean fire-and-forget. Prompt cancellation still cancels every child owned by that prompt.
    pub run_in_background: bool,
    /// When false, the subagent's completion is NOT buffered for the
    /// between-turn "idle completion" reminder — used by harness-internal
    /// subagents like the goal planner/classifier that the model must never see.
    pub surface_completion: bool,
    pub await_to_completion: bool,
    /// Harness-only: seed child with normalized parent conversation, then append
    /// `prompt`. Not on TaskToolInput. Successful `resume_from` takes precedence.
    pub fork_context: bool,
    /// Jev approved worker-model routing for this fresh planning or review task.
    pub jev_worker_ok: bool,
    pub owner: SubagentOwner,
    pub cancel_token: CancellationToken,
    pub spawn_root: SpawnRootSpan,
}

#[derive(Debug, Default)]
pub struct SpawnRootSpan {
    span: Option<tracing::Span>,
    traceparent: Option<String>,
}

impl Clone for SpawnRootSpan {
    fn clone(&self) -> Self {
        Self {
            span: None,
            traceparent: self.traceparent.clone(),
        }
    }
}

impl SpawnRootSpan {
    pub fn new(span: tracing::Span) -> Self {
        let traceparent = distill_otel::span_traceparent(&span);
        Self {
            span: Some(span),
            traceparent,
        }
    }

    pub fn take_span(&mut self) -> Option<tracing::Span> {
        self.span.take()
    }

    pub fn traceparent(&self) -> Option<&str> {
        self.traceparent.as_deref()
    }
}

impl SubagentRequest {
    pub fn from_scheduler_loop(&self) -> bool {
        self.runtime_overrides.loop_task_id.is_some()
    }

    /// The caller blocks on the foreground await budget (neither backgrounded
    /// nor awaiting to completion).
    pub fn awaits_in_foreground(&self) -> bool {
        !self.run_in_background && !self.await_to_completion
    }
}

/// Spawn command envelope owned by the coordinator mailbox.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentSpawnRequest {
    pub request: Box<SubagentRequest>,
    #[educe(Debug(ignore))]
    pub result_tx: oneshot::Sender<SubagentResult>,
    /// Fired once when the child is recorded pending or queued. Independent of [`Self::result_tx`],
    /// which stays the terminal completion or a definite pre-start reject. Only Task background
    /// mode attaches this; scheduler-loop fires leave it `None`.
    #[educe(Debug(ignore))]
    pub registered_tx: Option<oneshot::Sender<()>>,
}

impl std::ops::Deref for SubagentSpawnRequest {
    type Target = SubagentRequest;

    fn deref(&self) -> &Self::Target {
        &self.request
    }
}

impl SubagentSpawnRequest {
    /// Build and send a reply while the plain request remains borrowable. Primarily useful for
    /// channel adapters and deterministic test harnesses; production lifecycle replies are owned by
    /// `SubagentCoordinator`.
    pub fn respond_with(
        self,
        build: impl FnOnce(&SubagentRequest) -> SubagentResult,
    ) -> Result<(), SubagentResult> {
        let result = build(&self.request);
        self.result_tx.send(result)
    }

    /// Signal that the child was recorded pending or queued.
    pub fn notify_registered(&mut self) {
        if let Some(tx) = self.registered_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Per-spawn dynamic runtime overrides for a subagent. Optional values inherit from the parent or
/// role default. Explicit values take precedence over role defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelOverrideProvenance {
    /// Internal harness, role, persona, or config resolution.
    #[default]
    Harness,
    /// A model-facing `Task.model` argument.
    Tool,
}

#[derive(Debug, Clone, Default)]
pub struct SubagentRuntimeOverrides {
    /// Host-owned recursive policy; never accepted from model JSON.
    pub execution_policy: Option<ExecutionPolicy>,
    /// Coordinator-owned immediate-spawner defaults, separate from caller pins.
    pub inherited_model: Option<String>,
    pub inherited_reasoning_effort: Option<String>,
    pub inherited_cwd: Option<String>,
    /// Override the model (e.g. "test-model").
    pub model: Option<String>,
    /// Whether `model` came from a model-facing Task call or internal harness logic.
    pub model_override_provenance: ModelOverrideProvenance,
    /// Override reasoning effort (e.g. "low", "medium", "high").
    pub reasoning_effort: Option<String>,
    /// Named persona/SOUL template to apply.
    pub persona: Option<String>,
    /// Capability mode controlling tool access.
    pub capability_mode: Option<SubagentCapabilityMode>,
    /// Isolation mode for child execution environment.
    /// `None` means "use role/persona default" (which itself defaults to `None`/shared workspace).
    pub isolation: Option<SubagentIsolationMode>,
    /// `/goal`-only harness override: the `agent_type` (e.g. `"cursor"`, `"distill-plan"`) whose `AgentDefinition` decides the child's harness
    /// flavor — system prompt + toolset — applied REGARDLESS of the parent agent (so a session can pin a compat-harness verifier and vice versa).
    /// Orthogonal to `subagent_type`, which still selects the toolset-role (implementer vs explorer).
    pub harness_agent_type: Option<String>,
    pub completion_output_cap: Option<usize>,
    pub spawn_depth: Option<u32>,
    /// Host-owned: the root user ask explicitly requested subagents, delegation
    /// or parallel work, so this turn's children may nest one level deeper.
    /// Never accepted from model JSON.
    pub explicit_parallel_request: bool,
    pub output_token_budget: Option<u64>,
    pub output_schema: Option<serde_json::Value>,
    pub loop_task_id: Option<String>,
    /// Absolute paths the child declared it will edit (Task `files`).
    pub declared_files: Vec<String>,
    /// Live subagents sharing the workspace; the coordinator fills this when the child starts.
    pub live_siblings: Vec<super::file_ownership::SiblingFiles>,
}

pub fn intersect_capability_modes(
    requested: Option<SubagentCapabilityMode>,
    ceiling: Option<SubagentCapabilityMode>,
) -> Option<SubagentCapabilityMode> {
    use SubagentCapabilityMode as Mode;
    match (requested, ceiling) {
        (None, None) => None,
        (Some(mode), None) | (None, Some(mode)) => Some(mode),
        (Some(Mode::All), Some(mode)) | (Some(mode), Some(Mode::All)) => Some(mode),
        (Some(Mode::ReadOnly), Some(_)) | (Some(_), Some(Mode::ReadOnly)) => Some(Mode::ReadOnly),
        (Some(Mode::ReadWrite), Some(Mode::ReadWrite)) => Some(Mode::ReadWrite),
        (Some(Mode::Execute), Some(Mode::Execute)) => Some(Mode::Execute),
        (Some(Mode::ReadWrite), Some(Mode::Execute))
        | (Some(Mode::Execute), Some(Mode::ReadWrite)) => Some(Mode::ReadOnly),
    }
}

/// Eligible Task descendants share the root switch and depth ceiling. Fresh
/// ordinary roots keep a disabled switch; harness roles never inherit it.
#[derive(Debug, Clone)]
pub struct ExecutionPolicy {
    pub mode: Arc<distill_tool_types::AtomicExecutionMode>,
    pub max_depth: u32,
    pub off_max_depth: u32,
    /// The modes on their v2 policy row; the row names the mode's depth.
    pub v2: distill_tool_types::V2Modes,
    /// Ceiling an explicit user ask for subagents lifted this policy to. The
    /// mode's own cap still applies to every other turn; `SubagentDepth::None`
    /// never nests, so it ignores this.
    pub explicit_nesting_ceiling: Option<u32>,
    pub capability_ceiling: Option<SubagentCapabilityMode>,
    pub allowed_subagent_types: Option<Vec<String>>,
}

impl ExecutionPolicy {
    pub fn is_enabled(&self) -> bool {
        self.mode.load() != distill_tool_types::ExecutionMode::Normal
    }

    pub fn effective_max_depth(&self) -> u32 {
        use distill_tool_types::SubagentDepth;
        let mode_depth = match self.v2.policy(self.mode.load()).runtime.subagent_depth {
            SubagentDepth::Default => self.off_max_depth,
            SubagentDepth::One => self.max_depth.min(self.off_max_depth).min(1),
            SubagentDepth::Max => self.max_depth,
            // A 100x night's children start their own judges, up to the user's ceiling.
            SubagentDepth::Two => self.max_depth.min(2),
            SubagentDepth::None => return 0,
        };
        self.explicit_nesting_ceiling
            .map_or(mode_depth, |ceiling| mode_depth.max(ceiling))
    }

    /// Whether an explicit user request for subagents may admit one nesting
    /// level below the spawner. `None` keeps the mode's no-nesting cap.
    pub fn explicit_request_can_nest(&self) -> bool {
        use distill_tool_types::SubagentDepth;
        !matches!(
            self.v2.policy(self.mode.load()).runtime.subagent_depth,
            SubagentDepth::None
        )
    }
}
register_resource!("distill", "ExecutionPolicy", ExecutionPolicy);

/// Re-export of [`distill_tool_types::is_not_sentinel`] for existing call sites.
pub use distill_tool_types::is_not_sentinel;

/// Sanitize a model-emitted `cwd` argument for the `task` tool. Strips stray surrounding quote/backtick characters (matched or unmatched),
/// trims whitespace, expands a leading `~` to the user's home directory, and rejects sentinel placeholders (`""`, `"null"`, `"none"`,
/// `"undefined"`). Returns `Some(cleaned)` for a usable path, `None` if the value should be treated as absent.
pub fn sanitize_cwd_value(s: &str) -> Option<String> {
    let unquoted = s.trim().trim_matches(['"', '\'', '`']);
    // Re-trim after stripping quotes: this trim flows into the returned
    // value; the trim inside `is_not_sentinel` does not.
    let cleaned = unquoted.trim();
    if !is_not_sentinel(cleaned) {
        return None;
    }
    Some(shellexpand::tilde(cleaned).into_owned())
}

/// Extension methods for [`SubagentCapabilityMode`] that depend on this crate's
/// tool-config internals (`ToolKind` / `ToolServerConfig`).
pub trait SubagentCapabilityModeExt {
    /// Filter a tool config to only include tools allowed by this mode. Uses the `kind` field on each `ToolConfig`,
    /// populated automatically by `for_tool::<T>()` / `From<&T: Tool>` at toolset construction time. Tools without a `kind`
    /// (e.g. MCP/custom tools via `ToolConfig::from_id()`) are preserved unconditionally.
    fn filter_tool_config(self, config: &mut crate::registry::types::ToolServerConfig);

    /// Return the set of `ToolKind`s allowed under this capability mode.
    fn allowed_tool_kinds(self) -> &'static [crate::types::tool::ToolKind];

    /// Whether a tool of `kind` survives [`Self::filter_tool_config`] (`All` filters nothing).
    fn allows_tool_kind(self, kind: crate::types::tool::ToolKind) -> bool;
}

/// Prune background-task lifecycle tools (`get_task_output` / `kill_task`) when
/// no tool that can spawn background work remains in the config.
pub fn prune_orphaned_background_task_tools(config: &mut crate::registry::types::ToolServerConfig) {
    use crate::types::tool::ToolKind;

    let has_task_tool = config
        .tools
        .iter()
        .any(|tc| tc.kind == Some(ToolKind::Task));
    let has_background_capable_bash = config.tools.iter().any(is_background_capable_bash_tool);
    if has_task_tool || has_background_capable_bash {
        return;
    }

    config.tools.retain(|tc| {
        !matches!(
            tc.kind,
            Some(ToolKind::BackgroundTaskAction | ToolKind::KillTaskAction)
        )
    });
}

fn is_background_capable_bash_tool(tc: &crate::registry::types::ToolConfig) -> bool {
    match tc.id.as_str() {
        "Distill:run_terminal_cmd" | "DistillConcise:run_terminal_cmd" => tc
            .params
            .as_ref()
            .and_then(|params| params.get("enabled_background"))
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        "OpenCode:bash" => true,
        _ => false,
    }
}

impl SubagentCapabilityModeExt for SubagentCapabilityMode {
    fn filter_tool_config(self, config: &mut crate::registry::types::ToolServerConfig) {
        if self == Self::All {
            return;
        }
        let allowed = self.allowed_tool_kinds();
        config.tools.retain(|tc| match tc.kind {
            Some(k) => allowed.contains(&k),
            None => true,
        });
        prune_orphaned_background_task_tools(config);
    }

    fn allows_tool_kind(self, kind: crate::types::tool::ToolKind) -> bool {
        self == Self::All || self.allowed_tool_kinds().contains(&kind)
    }

    /// Return the set of `ToolKind`s allowed under this capability mode.
    /// `Code` is in every mode: a script reaches only the tools its own session kept, so it adds no capability.
    fn allowed_tool_kinds(self) -> &'static [crate::types::tool::ToolKind] {
        use crate::types::tool::ToolKind;
        match self {
            Self::ReadOnly => &[
                ToolKind::Read,
                ToolKind::ListDir,
                ToolKind::List,
                ToolKind::Search,
                ToolKind::Lsp,
                ToolKind::Plan,
                ToolKind::MemorySearch,
                ToolKind::MemoryGet,
                ToolKind::WebSearch,
                ToolKind::WebFetch,
                ToolKind::BackgroundTaskAction,
                ToolKind::KillTaskAction,
                ToolKind::Task,
                ToolKind::EnterPlan,
                ToolKind::ExitPlan,
                ToolKind::AskUser,
                ToolKind::Skill,
                ToolKind::Code,
            ],
            Self::ReadWrite => &[
                ToolKind::Read,
                ToolKind::ListDir,
                ToolKind::List,
                ToolKind::Search,
                ToolKind::Lsp,
                ToolKind::Edit,
                ToolKind::Write,
                ToolKind::Delete,
                ToolKind::Move,
                ToolKind::Feedback,
                ToolKind::Plan,
                ToolKind::MemorySearch,
                ToolKind::MemoryGet,
                ToolKind::WebSearch,
                ToolKind::WebFetch,
                ToolKind::ImageGen,
                ToolKind::VideoGen,
                ToolKind::ImageToVideo,
                ToolKind::ReferenceToVideo,
                ToolKind::BackgroundTaskAction,
                ToolKind::KillTaskAction,
                ToolKind::Task,
                ToolKind::ActiveAgentMessage,
                ToolKind::EnterPlan,
                ToolKind::ExitPlan,
                ToolKind::AskUser,
                ToolKind::Skill,
                ToolKind::Code,
            ],
            Self::Execute => &[
                ToolKind::Read,
                ToolKind::ListDir,
                ToolKind::List,
                ToolKind::Search,
                ToolKind::Lsp,
                ToolKind::Execute,
                ToolKind::Plan,
                ToolKind::MemorySearch,
                ToolKind::MemoryGet,
                ToolKind::WebSearch,
                ToolKind::WebFetch,
                ToolKind::BackgroundTaskAction,
                ToolKind::KillTaskAction,
                ToolKind::Task,
                ToolKind::ActiveAgentMessage,
                ToolKind::EnterPlan,
                ToolKind::ExitPlan,
                ToolKind::AskUser,
                ToolKind::Skill,
                ToolKind::Code,
            ],
            Self::All => &[
                ToolKind::Read,
                ToolKind::ListDir,
                ToolKind::List,
                ToolKind::Search,
                ToolKind::Lsp,
                ToolKind::Edit,
                ToolKind::Write,
                ToolKind::Delete,
                ToolKind::Move,
                ToolKind::Feedback,
                ToolKind::Execute,
                ToolKind::Plan,
                ToolKind::MemorySearch,
                ToolKind::MemoryGet,
                ToolKind::WebSearch,
                ToolKind::WebFetch,
                ToolKind::ImageGen,
                ToolKind::VideoGen,
                ToolKind::ImageToVideo,
                ToolKind::ReferenceToVideo,
                ToolKind::BackgroundTaskAction,
                ToolKind::KillTaskAction,
                ToolKind::Task,
                ToolKind::EnterPlan,
                ToolKind::ExitPlan,
                ToolKind::AskUser,
                ToolKind::Skill,
                ToolKind::Code,
            ],
        }
    }
}

/// Result returned by a completed subagent.
#[derive(Debug, Clone)]
pub struct SubagentResult {
    pub success: bool,
    /// The subagent's final output text. Stored as `Arc<str>` so cloning into per-consumer summaries
    /// (`SubagentCompletionSummary`, snapshot status, etc.) is a refcount bump rather than a full copy. Subagent outputs
    /// can be arbitrarily large (entire transcript), so this matters at scale.
    pub output: Arc<str>,
    /// Error message if the subagent failed.
    pub error: Option<String>,
    /// True if the subagent was cancelled (by user or model).
    /// Distinct from failure — cancellation is intentional.
    pub cancelled: bool,
    pub subagent_id: String,
    /// The child session ID (same as subagent_id for MVP).
    pub child_session_id: String,
    pub tool_calls: u32,
    pub turns: u32,
    pub duration_ms: u64,
    /// Effective model id the child ran on, when known.
    pub model: Option<String>,
    pub tokens_used: u64,
    pub output_tokens_used: u64,
    pub total_tokens_used: u64,
    pub output_usage_incomplete: bool,
    /// Path to the isolated worktree if one was created.
    pub worktree_path: Option<String>,
    /// Set when a blocking caller was handed a still-running child after the foreground await budget (queued or in-flight
    /// auto-background). Not a completion — `success` stays false so `status()` is not `"completed"`; branch on this before
    /// `success`. Task `run_in_background` start is a separate registration signal, not this flag on `spawn()`.
    pub backgrounded: bool,
}

impl Default for SubagentResult {
    fn default() -> Self {
        Self {
            success: false,
            output: Arc::from(""),
            error: None,
            cancelled: false,
            subagent_id: String::new(),
            child_session_id: String::new(),
            tool_calls: 0,
            turns: 0,
            duration_ms: 0,
            model: None,
            tokens_used: 0,
            output_tokens_used: 0,
            total_tokens_used: 0,
            output_usage_incomplete: false,
            worktree_path: None,
            backgrounded: false,
        }
    }
}

impl SubagentResult {
    #[must_use]
    pub fn failed(
        subagent_id: impl Into<String>,
        child_session_id: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        SubagentResult {
            error: Some(error.into()),
            subagent_id: subagent_id.into(),
            child_session_id: child_session_id.into(),
            ..SubagentResult::default()
        }
    }

    #[must_use]
    pub fn cancelled(
        subagent_id: impl Into<String>,
        child_session_id: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        SubagentResult {
            cancelled: true,
            ..SubagentResult::failed(subagent_id, child_session_id, error)
        }
    }

    #[must_use]
    pub fn backgrounded(
        subagent_id: impl Into<String>,
        child_session_id: impl Into<String>,
    ) -> Self {
        SubagentResult {
            backgrounded: true,
            subagent_id: subagent_id.into(),
            child_session_id: child_session_id.into(),
            ..SubagentResult::default()
        }
    }

    /// Terminal status string: `"cancelled"`, `"completed"`, or `"failed"`.
    pub fn status(&self) -> &'static str {
        if self.cancelled {
            "cancelled"
        } else if self.success {
            "completed"
        } else {
            "failed"
        }
    }
}

// Query protocol

/// Query sent by `TaskOutputTool` to the shared coordinator actor.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentQueryRequest {
    /// The subagent ID to look up.
    pub subagent_id: String,
    /// Restrict the lookup to children owned by this parent session.
    pub parent_session_id: Option<String>,
    /// If true, coordinator waits for completion (up to timeout) before responding.
    pub block: bool,
    /// Max wait time in ms when blocking. Default 30s.
    pub timeout_ms: Option<u64>,
    /// Oneshot for the coordinator to send back the snapshot.
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Option<SubagentSnapshot>>,
}

#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentLoopUnitActiveRequest {
    pub task_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<bool>,
}

/// Point-in-time snapshot of a subagent's state.
/// Returned by the coordinator in response to a `SubagentQueryRequest`.
#[derive(Debug, Clone)]
pub struct SubagentSnapshot {
    pub subagent_id: String,
    pub description: String,
    pub subagent_type: String,
    pub status: SubagentSnapshotStatus,
    /// Wall-clock start time (epoch ms).
    pub started_at_epoch_ms: u64,
    /// Elapsed wall-clock time in milliseconds.
    pub duration_ms: u64,
    /// Persona used by this subagent, if any.
    pub persona: Option<String>,
}

/// Lifecycle metadata returned to shell presentation and extension callers.
#[derive(Debug, Clone)]
pub struct SubagentInspection {
    pub snapshot: SubagentSnapshot,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub fork_parent_prompt_id: Option<String>,
    pub resumed_from: Option<String>,
}

impl SubagentSnapshot {
    /// Whether the child is still in flight (initializing or running) — the
    /// shared liveness rule every driver's blocking query loops on.
    pub fn is_running(&self) -> bool {
        matches!(
            self.status,
            SubagentSnapshotStatus::Running { .. } | SubagentSnapshotStatus::Initializing
        )
    }
}

/// Status of a subagent snapshot.
#[derive(Debug, Clone)]
pub enum SubagentSnapshotStatus {
    /// Subagent is being set up (creating worktree, resolving config, spawning
    /// session). Queries during this phase should report the subagent as
    /// initializing rather than "not found".
    Initializing,
    /// Child session is still running. Fields are populated from the child
    /// session's `SessionSignals` snapshot at query time (pull-based).
    Running {
        /// Number of completed turns so far.
        turn_count: u32,
        /// Total tool calls executed so far.
        tool_call_count: u32,
        /// Current tokens used in the context window.
        tokens_used: u64,
        /// Total context window capacity (tokens).
        context_window_tokens: u64,
        /// Context window usage as a percentage (0–100).
        context_usage_pct: u8,
        /// Distinct tool names called so far (e.g. `["bash", "read_file"]`).
        tools_used: Vec<String>,
        /// Latest tool call titles, oldest first, capped. Live UI hint.
        recent_activity: Vec<String>,
        /// Number of errors encountered so far.
        error_count: u32,
    },
    /// Child session completed successfully.
    Completed {
        output: String,
        tool_calls: u32,
        turns: u32,
        worktree_path: Option<String>,
        /// Effective model id the child ran on, when known.
        model: Option<String>,
    },
    /// Child session failed or crashed.
    Failed { error: String },
    /// Child session was cancelled (by user or model).
    Cancelled { reason: Option<String> },
}

impl SubagentSnapshotStatus {
    /// Returns `true` for terminal states: `Completed`, `Failed`, `Cancelled`.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. } | Self::Failed { .. } | Self::Cancelled { .. }
        )
    }
}

// Cancel protocol

#[derive(Debug, Clone)]
pub enum SubagentCancelTarget {
    SubagentId(String),
    /// Turn-scoped cancel (soft cancel / max-turns).
    ParentPromptId(String),
    /// User Stop / Esc with cancel_subagents — prior-turn background too.
    ParentSession,
    WorkflowRunId(String),
}

/// Cancel request sent by `KillTaskTool` or session cancellation paths.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentCancelRequest {
    pub parent_session_id: Option<String>,
    pub target: SubagentCancelTarget,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<SubagentCancelOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentCancelOutcome {
    Cancelled,
    AlreadyFinished { status: String },
    NotFound,
}

/// Summary of a finished subagent, used for between-turn delivery and the auto-wake prompt.
/// Session ownership lives on the coordinator's `BufferedCompletion` wrapper;
/// drains are scoped there, so delivered summaries carry no owner field.
#[derive(Debug, Clone)]
pub struct SubagentCompletionSummary {
    /// The tool's view of the child, except `Completed.output` is empty; the text lives in `output`.
    pub snapshot: SubagentSnapshot,
    /// Scheduled task that launched this child, when applicable.
    pub loop_task_id: Option<String>,
    /// For the digest bullet; the snapshot carries it only when completed.
    pub tool_calls: u32,
    /// The final text, or its head when `completion_output_cap` or the buffered cap applies;
    /// refcount-shared with `SubagentResult.output` when uncut.
    pub output: Arc<str>,
    /// `SubagentResult.output.len()` before any cap; `output.len()` below it means a poll has more.
    pub full_output_bytes: usize,
}

impl SubagentCompletionSummary {
    pub fn subagent_id(&self) -> &str {
        &self.snapshot.subagent_id
    }
}

/// Multi-wait request: block until one or all of the listed subagents finish.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentMultiWaitRequest {
    pub subagent_ids: Vec<String>,
    pub mode: WaitMode,
    pub timeout_ms: Option<u64>,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Vec<Option<SubagentSnapshot>>>,
}

/// Request to drain buffered completion summaries.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentCompletionsRequest {
    pub parent_session_id: Option<String>,
    /// Left buffered rather than returned: the requester delivers these itself and a later ledger-filtered drain discards the copies.
    pub suppress_ids: Vec<String>,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Vec<SubagentCompletionSummary>>,
}

/// Live subagents and whether finished-subagent usage is still missing from the parent bill.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentOutstandingReply {
    /// Turn-blocking (foreground) children still pending or active.
    pub live_ids: Vec<String>,
    /// A background child is still running: its spend is missing from the
    /// prompt report but reaches the session ledger when it finishes.
    pub background_live: bool,
    /// A background child of the whole parent session, from any prompt, is
    /// still running. `background_live` only covers the queried prompt.
    pub session_background_live: bool,
    pub subagent_usage_not_applied: bool,
}

#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentOutstandingRequest {
    pub parent_session_id: String,
    pub prompt_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<SubagentOutstandingReply>,
}

#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentWaitPromptDrainedRequest {
    pub parent_session_id: String,
    pub prompt_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<SubagentOutstandingReply>,
}

/// Clear sticky incomplete after freeze/cancel has snapshotted the bill.
#[derive(Debug)]
pub struct SubagentClearUsageNotAppliedRequest {
    pub parent_session_id: String,
    pub prompt_id: String,
}

/// Mark sticky incomplete for a parent prompt (usage apply failed).
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentMarkUsageNotAppliedRequest {
    pub parent_session_id: String,
    pub prompt_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<()>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubagentRegistryCounts {
    pub pending: usize,
    pub active: usize,
    pub completed: usize,
    /// Spawns parked at the session's concurrent limit, not yet started.
    pub queued: usize,
}

#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentRegistryCountsRequest {
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<SubagentRegistryCounts>,
}

/// Request for full metadata plus a resolved progress snapshot.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentInspectRequest {
    pub subagent_id: String,
    pub parent_session_id: Option<String>,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Option<SubagentInspection>>,
}

/// Request for all running children owned by one parent session.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentListRunningRequest {
    pub parent_session_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Vec<SubagentInspection>>,
}

/// Fork/resume provenance retained by the shared coordinator.
#[derive(Debug, Clone, Default)]
pub struct SubagentProvenance {
    pub fork_parent_prompt_id: Option<String>,
    pub resumed_from: Option<String>,
}

/// Reference to a child spawned during one parent prompt.
#[derive(Debug, Clone)]
pub struct SpawnedSubagentRef {
    pub subagent_id: String,
    pub child_session_id: String,
    pub subagent_type: String,
    pub description: String,
    pub persona: Option<String>,
    pub resumed_from: Option<String>,
}

/// Request for prompt-scoped spawned-child references.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentSpawnedRefsRequest {
    pub parent_session_id: String,
    pub prompt_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Vec<SpawnedSubagentRef>>,
}

/// In-memory source data used by a runtime adapter to resume a child.
#[derive(Debug, Clone)]
pub struct SubagentResumeSource {
    pub subagent_id: String,
    pub child_session_id: String,
    pub child_cwd: String,
    pub worktree_path: Option<String>,
    pub snapshot_ref: Option<String>,
    pub subagent_type: String,
    pub persona: Option<String>,
    pub model_id: Option<String>,
}

/// Result of a resume-source lookup.
#[derive(Debug, Clone)]
pub enum SubagentResumeLookup {
    Active,
    /// Boxed so the unit variants stay small (`clippy::large_enum_variant`).
    Completed(Box<SubagentResumeSource>),
    Missing,
}

// Validate-type protocol

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SubagentValidateTypeOutcome {
    Ok,
    /// `available` is sorted by `str::cmp` and filtered by `[subagents.toggle]`.
    Unknown {
        available: Vec<String>,
    },
    Disabled,
    NotAllowed {
        allowed: Vec<String>,
    },
    /// Coordinator produced no verdict (busy past the timeout, dropped the
    /// responder, or an internal resolution fault); distinct from `Unknown`
    /// (the type may be valid) — a retry can succeed.
    ValidationUnavailable,
    /// The coordinator channel is closed — it has shut down, so retries fail
    /// instantly.
    CoordinatorGone,
}

#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentValidateTypeRequest {
    pub subagent_type: String,
    pub parent_session_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<SubagentValidateTypeOutcome>,
}

// Describe-type protocol

/// Outcome of a `describe_subagent_type` round-trip. Mirrors [`SubagentValidateTypeOutcome`] but, on success,
/// additionally carries the resolved toolset summary (tool names + capability flags) so the parent can gate per-role
/// capability and render per-role prompts WITHOUT spawning the toolset.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SubagentDescribeOutcome {
    Ok(SubagentTypeSummary),
    /// The type does not resolve to an agent definition. `available` is
    /// sorted by `str::cmp` and filtered by `[subagents.toggle]`.
    Unknown {
        available: Vec<String>,
    },
    /// The type resolves but is not on the parent's allow-list.
    NotAllowed {
        allowed: Vec<String>,
    },
    /// The type resolves but is disabled via `[subagents.toggle]`.
    Disabled,
    /// Coordinator unreachable / responder dropped / timed out — treat as
    /// fail-open (the type may be valid; the description just could not be
    /// obtained).
    Unavailable,
}

/// Resolved toolset summary for a subagent type. Built by the coordinator from the type's
/// `AgentDefinition` AFTER the same parent-dependent toolset re-selection a real spawn applies, so
/// a parent's described tool names match what the child would actually get.
#[derive(Debug, Clone, Default)]
pub struct SubagentTypeSummary {
    /// Client-facing tool name per [`ToolKind`](crate::types::tool::ToolKind), derived exactly like the finalize-time
    /// `kind_to_name` map: `ToolConfig::resolve_client_name(&entry.id)` (the `name_override` when set, else the unqualified
    /// tool id). First tool per kind wins, matching `FinalizedToolset`.
    pub tool_names: std::collections::HashMap<crate::types::tool::ToolKind, String>,
    /// The toolset has a [`ToolKind::Read`](crate::types::tool::ToolKind::Read) tool.
    pub can_read: bool,
    /// The toolset has a [`ToolKind::Search`](crate::types::tool::ToolKind::Search)
    /// tool (grep maps to `Search`).
    pub can_search: bool,
    /// The toolset has a [`ToolKind::Execute`](crate::types::tool::ToolKind::Execute)
    /// tool (terminal/bash maps to `Execute`).
    pub can_execute: bool,
}

#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentDescribeRequest {
    pub subagent_type: String,
    /// `/goal`-only harness override mirrored from [`SubagentRuntimeOverrides::harness_agent_type`]: the coordinator resolves the toolset for
    /// `(subagent_type, harness_agent_type)` so the per-role capability gate + prompt tool names reflect the harness the spawn will actually run
    /// on. `None` ⇒ the parent agent decides the flavor (unchanged behavior).
    pub harness_agent_type: Option<String>,
    pub parent_session_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<SubagentDescribeOutcome>,
}

/// Coordinator message enum. Kept exhaustive so every actor command is handled.
pub enum SubagentEvent {
    Spawn(SubagentSpawnRequest),
    Query(SubagentQueryRequest),
    Cancel(SubagentCancelRequest),
    ListActive(SubagentListActiveRequest),
    ListRunning(SubagentListRunningRequest),
    Completions(SubagentCompletionsRequest),
    /// `Completions` without draining; the requester's ledger discards the copies at a later drain. `suppress_ids` is ignored.
    PeekCompletions(SubagentCompletionsRequest),
    /// Cancel children of `parent_session_id` and drop its buffered completions.
    /// `respond_to`, if set, resolves when no children remain (caller should
    /// time-bound the wait).
    TeardownSession {
        parent_session_id: String,
        respond_to: Option<oneshot::Sender<()>>,
    },
    /// Re-open Task spawns for a parent session after a prior ParentSession stop.
    /// Emitted at the start of each user turn so Stop's late-spawn gate does not
    /// permanently block the next prompt.
    OpenSpawnAdmission {
        parent_session_id: String,
    },
    Outstanding(SubagentOutstandingRequest),
    WaitPromptDrained(SubagentWaitPromptDrainedRequest),
    ClearUsageNotApplied(SubagentClearUsageNotAppliedRequest),
    MarkUsageNotApplied(SubagentMarkUsageNotAppliedRequest),
    RegistryCounts(SubagentRegistryCountsRequest),
    Inspect(SubagentInspectRequest),
    SpawnedRefs(SubagentSpawnedRefsRequest),
    ValidateType(SubagentValidateTypeRequest),
    DescribeType(SubagentDescribeRequest),
    LoopUnitActive(SubagentLoopUnitActiveRequest),
}

// Resource types

/// One shared channel to the subagent coordinator, cloned into each session.
#[derive(Clone, Educe)]
#[educe(Debug)]
pub struct SubagentEventSender(#[educe(Debug(ignore))] pub mpsc::UnboundedSender<SubagentEvent>);

impl SubagentEventSender {
    pub fn send(&self, event: SubagentEvent) -> Result<(), mpsc::error::SendError<SubagentEvent>> {
        self.0.send(event)
    }
}

impl From<mpsc::UnboundedSender<SubagentEvent>> for SubagentEventSender {
    fn from(tx: mpsc::UnboundedSender<SubagentEvent>) -> Self {
        Self(tx)
    }
}

register_resource!("distill", "SubagentEventSender", SubagentEventSender);

// Active subagent listing (compaction)

/// Lightweight summary of a running subagent. The shared coordinator produces this through the
/// channel protocol, and the compaction pipeline consumes it through `RunningSubagentSummary`.
#[derive(Debug, Clone)]
pub struct ActiveSubagentSummary {
    /// The subagent's unique ID (same ID used by `get_task_output` / `kill_task`).
    pub subagent_id: String,
    /// The agent type name (e.g. "Explore", "general-purpose", "Plan").
    pub subagent_type: String,
    /// Human-readable description of what the subagent is doing.
    pub description: String,
    /// Wall-clock elapsed time since the subagent was spawned, in milliseconds.
    pub elapsed_ms: u64,
}

/// Request to list currently-running subagents for a specific parent session. Sent by the
/// compaction pipeline in `SessionActor::run_compact_inner()`. Handled by the shared coordinator
/// actor.
#[derive(Educe)]
#[educe(Debug)]
pub struct SubagentListActiveRequest {
    pub parent_session_id: String,
    #[educe(Debug(ignore))]
    pub respond_to: oneshot::Sender<Vec<ActiveSubagentSummary>>,
}

/// Current nesting depth (top-level = 0; child = parent + 1).
#[derive(Debug, Clone)]
pub struct SubagentDepthCounter(pub u32);

register_resource!("distill", "SubagentDepthCounter", SubagentDepthCounter);

/// Host-injected max nesting depth; absent → [`super::MAX_SUBAGENT_DEPTH`].
#[derive(Debug, Clone, Copy)]
pub struct MaxSubagentDepth(pub u32);

register_resource!("distill", "MaxSubagentDepth", MaxSubagentDepth);

/// Session-scoped validator for model-facing `Task.model` arguments. Returns an error message for
/// an invalid slug and `None` for a valid slug. The closure reads the live model catalog so
/// refreshes apply without rebuilding the tool bridge.
type TaskModelValidationFn = dyn Fn(&str) -> Option<String> + Send + Sync;

#[derive(Clone)]
pub struct TaskModelValidator(Arc<TaskModelValidationFn>);

impl TaskModelValidator {
    pub fn new(validate: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(validate))
    }

    pub fn error_for(&self, model: &str) -> Option<String> {
        (self.0)(model)
    }
}

impl std::fmt::Debug for TaskModelValidator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskModelValidator").finish()
    }
}

register_resource!("distill", "TaskModelValidator", TaskModelValidator);

/// Carries the current session ID so TaskTool can set `parent_session_id`
/// on the `SubagentRequest`.
#[derive(Debug, Clone)]
pub struct SessionIdResource(pub String);

register_resource!("distill", "SessionIdResource", SessionIdResource);

/// Host-owned RAII token for an interruptible foreground wait.
pub trait ForegroundWaitGuard: Send {}

impl<T: Send> ForegroundWaitGuard for T {}

type ForegroundWaitFactory = dyn Fn() -> Box<dyn ForegroundWaitGuard> + Send + Sync;

/// Factory injected by hosts that expose a send-now wait window.
#[derive(Clone)]
pub struct SubagentForegroundWait(Arc<ForegroundWaitFactory>);

impl SubagentForegroundWait {
    pub fn new(factory: impl Fn() -> Box<dyn ForegroundWaitGuard> + Send + Sync + 'static) -> Self {
        Self(Arc::new(factory))
    }

    pub fn enter(&self) -> Box<dyn ForegroundWaitGuard> {
        (self.0)()
    }
}

impl std::fmt::Debug for SubagentForegroundWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubagentForegroundWait").finish()
    }
}

register_resource!("distill", "SubagentForegroundWait", SubagentForegroundWait);

/// Carries the current parent prompt/turn ID for TaskTool subagent scoping. Set by distill-shell
/// immediately before a prompt turn begins executing so subagents launched during that turn can be
/// cancelled together if the user aborts the turn.
#[derive(Debug, Clone)]
pub struct CurrentPromptIdResource(pub String);

register_resource!(
    "distill",
    "CurrentPromptIdResource",
    CurrentPromptIdResource
);

/// True while a `/goal` loop is active. Set by distill-shell at turn start. When true, `TaskCompletionReminder`
/// suppresses bg-task completion reminders (marking them reported) so async "task completed" nudges don't pull a weak
/// model off the goal continuation (e.g. relaunching a killed dev server).
#[derive(Debug, Clone, Copy, Default)]
pub struct GoalLoopActive(pub bool);

register_resource!("distill", "GoalLoopActive", GoalLoopActive);

/// Thread-local tracing capture for behavioral log-emission tests.
#[cfg(test)]
pub(crate) mod test_capture {
    use tokio::sync::mpsc;
    use tracing::Subscriber;
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;

    pub(crate) struct CapturedEvent {
        pub level: tracing::Level,
        pub fields: String,
    }

    pub(crate) struct CapturedTracing {
        pub events_rx: mpsc::UnboundedReceiver<CapturedEvent>,
        _guard: tracing::subscriber::DefaultGuard,
    }

    pub(crate) fn capture() -> CapturedTracing {
        let (tx, rx) = mpsc::unbounded_channel();
        let layer = CaptureLayer { tx };
        let subscriber = tracing_subscriber::registry().with(layer);
        let guard = tracing::subscriber::set_default(subscriber);
        CapturedTracing {
            events_rx: rx,
            _guard: guard,
        }
    }

    struct CaptureLayer {
        tx: mpsc::UnboundedSender<CapturedEvent>,
    }

    impl<S> Layer<S> for CaptureLayer
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            let mut visitor = FieldVisitor::default();
            event.record(&mut visitor);
            let _ = self.tx.send(CapturedEvent {
                level: *event.metadata().level(),
                fields: visitor.out,
            });
        }
    }

    #[derive(Default)]
    struct FieldVisitor {
        out: String,
    }

    impl tracing::field::Visit for FieldVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if !self.out.is_empty() {
                self.out.push(' ');
            }
            self.out.push_str(field.name());
            self.out.push('=');
            self.out.push_str(&format!("{value:?}"));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if !self.out.is_empty() {
                self.out.push(' ');
            }
            self.out.push_str(field.name());
            self.out.push('=');
            self.out.push_str(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::registry::types::{ToolConfig, ToolServerConfig};
    use crate::types::tool::ToolKind;

    use super::SubagentCapabilityMode;
    use super::SubagentCapabilityModeExt;

    /// Create a `ToolConfig` with the given id and kind set.
    fn tc(id: &str, kind: ToolKind) -> ToolConfig {
        let mut c = ToolConfig::from_id(id);
        c.kind = Some(kind);
        c
    }

    /// A one-level mode re-derives its cap from the policy row, so the lift an
    /// explicit user ask allows is recorded on its own; a no-nesting mode
    /// ignores it.
    #[test]
    fn an_explicit_request_lift_raises_the_one_level_cap_but_never_no_nesting() {
        use super::ExecutionPolicy;
        use distill_tool_types::{AtomicExecutionMode, ExecutionMode, V2Modes};
        let depth = |mode, v2, ceiling| {
            ExecutionPolicy {
                mode: std::sync::Arc::new(AtomicExecutionMode::new(mode)),
                max_depth: 1,
                off_max_depth: 1,
                v2,
                explicit_nesting_ceiling: ceiling,
                capability_ceiling: None,
                allowed_subagent_types: None,
            }
            .effective_max_depth()
        };
        let today = V2Modes::default();
        for mode in [
            ExecutionMode::Normal,
            ExecutionMode::Ultrafast,
            ExecutionMode::Ultrasave,
        ] {
            assert_eq!(depth(mode, today, None), 1, "{mode:?} keeps one level");
            assert_eq!(depth(mode, today, Some(2)), 2, "{mode:?} honors the ask");
        }
        let v2 = today.with(ExecutionMode::Ultrafast);
        assert_eq!(
            depth(ExecutionMode::Ultrafast, v2, Some(2)),
            0,
            "a no-nesting mode takes no subagents even on an explicit ask"
        );
    }

    /// 100x asks for two levels, but `max_depth` is the user's ceiling: a
    /// lower value stays. An explicit user ask still lifts it afterwards.
    #[test]
    fn two_levels_never_raise_the_users_depth_ceiling() {
        use super::ExecutionPolicy;
        use distill_tool_types::{AtomicExecutionMode, ExecutionMode, V2Modes};
        let depth = |max_depth, ceiling| {
            ExecutionPolicy {
                mode: std::sync::Arc::new(AtomicExecutionMode::new(ExecutionMode::X100)),
                max_depth,
                off_max_depth: max_depth,
                v2: V2Modes::default(),
                explicit_nesting_ceiling: ceiling,
                capability_ceiling: None,
                allowed_subagent_types: None,
            }
            .effective_max_depth()
        };
        assert_eq!(depth(1, None), 1, "a user ceiling of one stays one");
        assert_eq!(depth(2, None), 2);
        assert_eq!(depth(1, Some(2)), 2, "an explicit ask still lifts the cap");
    }

    #[test]
    fn read_only_filter_prunes_orphaned_background_task_tools() {
        let mut config = ToolServerConfig {
            tools: vec![
                tc("Distill:run_terminal_cmd", ToolKind::Execute),
                tc("Distill:read_file", ToolKind::Read),
                tc("Distill:list_dir", ToolKind::List),
                tc("Distill:grep", ToolKind::Search),
                tc("Distill:kill_task", ToolKind::KillTaskAction),
                tc("Distill:get_task_output", ToolKind::BackgroundTaskAction),
            ],
            behavior_preset: None,
        };

        SubagentCapabilityMode::ReadOnly.filter_tool_config(&mut config);

        let ids: Vec<&str> = config.tools.iter().map(|tc| tc.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["Distill:read_file", "Distill:list_dir", "Distill:grep",]
        );
    }

    #[test]
    fn read_only_filter_keeps_background_task_tools_when_task_tool_remains() {
        let mut config = ToolServerConfig {
            tools: vec![
                tc("Distill:run_terminal_cmd", ToolKind::Execute),
                tc("Distill:read_file", ToolKind::Read),
                tc("Distill:list_dir", ToolKind::List),
                tc("Distill:grep", ToolKind::Search),
                tc("Distill:kill_task", ToolKind::KillTaskAction),
                tc("Distill:get_task_output", ToolKind::BackgroundTaskAction),
                tc("Distill:task", ToolKind::Task),
            ],
            behavior_preset: None,
        };

        SubagentCapabilityMode::ReadOnly.filter_tool_config(&mut config);

        let ids: Vec<&str> = config.tools.iter().map(|tc| tc.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "Distill:read_file",
                "Distill:list_dir",
                "Distill:grep",
                "Distill:kill_task",
                "Distill:get_task_output",
                "Distill:task",
            ]
        );
    }

    #[test]
    fn capability_modes_include_lsp_kind() {
        use crate::types::tool::ToolKind;

        for mode in [
            SubagentCapabilityMode::ReadOnly,
            SubagentCapabilityMode::ReadWrite,
            SubagentCapabilityMode::Execute,
            SubagentCapabilityMode::All,
        ] {
            assert!(
                mode.allowed_tool_kinds().contains(&ToolKind::Lsp),
                "{mode:?} should preserve ToolKind::Lsp"
            );
        }
    }

    #[test]
    fn read_write_filter_keeps_background_capable_bash_when_explicitly_enabled() {
        let mut bash = tc("Distill:run_terminal_cmd", ToolKind::Execute);
        bash.params = Some(
            serde_json::json!({ "enabled_background": true })
                .as_object()
                .unwrap()
                .clone(),
        );
        let mut config = ToolServerConfig {
            tools: vec![bash],
            behavior_preset: None,
        };

        SubagentCapabilityMode::ReadWrite.filter_tool_config(&mut config);

        assert!(
            config.tools.is_empty(),
            "execute tools should still be filtered out"
        );
    }

    #[test]
    fn sanitize_cwd_value_strips_unmatched_leading_quote() {
        // Regression: stray leading double-quote from a model-emitted path.
        assert_eq!(
            super::sanitize_cwd_value("\"/Users/dev/work/project"),
            Some("/Users/dev/work/project".to_string()),
        );
    }

    #[test]
    fn sanitize_cwd_value_strips_matched_quotes() {
        assert_eq!(
            super::sanitize_cwd_value("\"/tmp\""),
            Some("/tmp".to_string())
        );
        assert_eq!(
            super::sanitize_cwd_value("'/tmp'"),
            Some("/tmp".to_string())
        );
        assert_eq!(
            super::sanitize_cwd_value("`/tmp`"),
            Some("/tmp".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_value_strips_unmatched_trailing_quote() {
        assert_eq!(
            super::sanitize_cwd_value("/tmp\""),
            Some("/tmp".to_string())
        );
    }

    #[test]
    fn sanitize_cwd_value_rejects_sentinels() {
        for sentinel in ["", "  ", "null", "Null", "NONE", "undefined", "  null  "] {
            assert_eq!(
                super::sanitize_cwd_value(sentinel),
                None,
                "sentinel {sentinel:?} should be None",
            );
        }
    }

    #[test]
    fn sanitize_cwd_value_rejects_quoted_sentinels() {
        for input in ["\"null\"", "'none'", "`undefined`", "\"\"", "''", "``"] {
            assert_eq!(
                super::sanitize_cwd_value(input),
                None,
                "quoted sentinel {input:?} should be None",
            );
        }
    }

    #[test]
    fn sanitize_cwd_value_trims_whitespace_inside_quotes() {
        assert_eq!(
            super::sanitize_cwd_value("\"  /tmp  \""),
            Some("/tmp".to_string()),
        );
    }

    #[test]
    fn sanitize_cwd_value_preserves_clean_paths() {
        assert_eq!(super::sanitize_cwd_value("/tmp"), Some("/tmp".to_string()));
        assert_eq!(
            super::sanitize_cwd_value("/Users/me/project"),
            Some("/Users/me/project".to_string()),
        );
    }

    #[test]
    fn sanitize_cwd_value_expands_tilde() {
        let expected = shellexpand::tilde("~/foo").into_owned();
        let got = super::sanitize_cwd_value("~/foo").expect("should sanitize");
        assert_eq!(got, expected);
        // If we have a real home dir, it should no longer start with `~`.
        if expected != "~/foo" {
            assert!(!got.starts_with('~'), "tilde should be expanded: {got:?}");
        }
    }

    #[test]
    fn sanitize_cwd_value_keeps_inner_quotes() {
        let input = "/path with \"quote\" inside/";
        assert_eq!(super::sanitize_cwd_value(input), Some(input.to_string()));
    }

    #[test]
    fn sanitize_cwd_value_is_idempotent() {
        for input in [
            "\"/tmp",
            "'/tmp'",
            "  /tmp  ",
            "/tmp",
            "~/foo",
            "/path with \"quote\" inside/",
        ] {
            let once = super::sanitize_cwd_value(input);
            let twice = once.as_deref().and_then(super::sanitize_cwd_value);
            assert_eq!(once, twice, "not idempotent for {input:?}");
        }
    }

    #[test]
    fn is_terminal_returns_true_for_completed() {
        let status = super::SubagentSnapshotStatus::Completed {
            output: "done".into(),
            tool_calls: 1,
            turns: 1,
            worktree_path: None,
            model: None,
        };
        assert!(status.is_terminal());
    }

    #[test]
    fn is_terminal_returns_true_for_failed() {
        let status = super::SubagentSnapshotStatus::Failed {
            error: "boom".into(),
        };
        assert!(status.is_terminal());
    }

    #[test]
    fn is_terminal_returns_true_for_cancelled() {
        let status = super::SubagentSnapshotStatus::Cancelled {
            reason: Some("user".into()),
        };
        assert!(status.is_terminal());
    }

    #[test]
    fn is_terminal_returns_false_for_running() {
        let status = super::SubagentSnapshotStatus::Running {
            turn_count: 0,
            tool_call_count: 0,
            tokens_used: 0,
            context_window_tokens: 0,
            context_usage_pct: 0,
            tools_used: vec![],
            recent_activity: Vec::new(),
            error_count: 0,
        };
        assert!(!status.is_terminal());
    }

    #[test]
    fn is_terminal_returns_false_for_initializing() {
        let status = super::SubagentSnapshotStatus::Initializing;
        assert!(!status.is_terminal());
    }

    #[test]
    fn wait_mode_serializes_to_snake_case() {
        assert_eq!(
            serde_json::to_string(&super::WaitMode::WaitAny).unwrap(),
            "\"wait_any\""
        );
        assert_eq!(
            serde_json::to_string(&super::WaitMode::WaitAll).unwrap(),
            "\"wait_all\""
        );
    }

    #[test]
    fn wait_mode_deserializes_from_snake_case() {
        let any: super::WaitMode = serde_json::from_str("\"wait_any\"").unwrap();
        assert!(matches!(any, super::WaitMode::WaitAny));
        let all: super::WaitMode = serde_json::from_str("\"wait_all\"").unwrap();
        assert!(matches!(all, super::WaitMode::WaitAll));
    }

    #[test]
    fn wait_mode_rejects_unknown_variant() {
        let result = serde_json::from_str::<super::WaitMode>("\"wait_first\"");
        assert!(result.is_err());
    }

    #[test]
    fn wait_mode_json_schema_has_two_variants() {
        let schema = schemars::schema_for!(super::WaitMode);
        let json = serde_json::to_string(&schema).unwrap();
        assert!(json.contains("wait_any"));
        assert!(json.contains("wait_all"));
    }

    #[test]
    fn completions_request_round_trips_through_channel() {
        use tokio::sync::{mpsc, oneshot};

        let (tx, mut rx) = mpsc::unbounded_channel::<super::SubagentCompletionsRequest>();
        let (respond_to, mut response_rx) = oneshot::channel();

        tx.send(super::SubagentCompletionsRequest {
            parent_session_id: Some("parent".into()),
            suppress_ids: vec!["id-1".into(), "id-2".into()],
            respond_to,
        })
        .unwrap();

        let req = rx.try_recv().unwrap();
        assert_eq!(req.parent_session_id.as_deref(), Some("parent"));
        assert_eq!(req.suppress_ids, vec!["id-1", "id-2"]);

        let summaries = vec![super::SubagentCompletionSummary {
            snapshot: super::SubagentSnapshot {
                subagent_id: "sub-1".into(),
                description: "test task".into(),
                subagent_type: "general-purpose".into(),
                status: super::SubagentSnapshotStatus::Completed {
                    output: String::new(),
                    tool_calls: 7,
                    turns: 3,
                    worktree_path: None,
                    model: None,
                },
                started_at_epoch_ms: 0,
                duration_ms: 1500,
                persona: None,
            },
            loop_task_id: None,
            tool_calls: 7,
            output: std::sync::Arc::from("subagent answer"),
            full_output_bytes: "subagent answer".len(),
        }];
        req.respond_to.send(summaries).unwrap();

        let result = response_rx.try_recv().unwrap();
        let [first] = result.as_slice() else {
            panic!("expected exactly one result, got {}", result.len());
        };
        assert_eq!(first.subagent_id(), "sub-1");
        assert_eq!(first.snapshot.duration_ms, 1500);
        assert_eq!(first.tool_calls, 7);
        assert!(matches!(
            first.snapshot.status,
            super::SubagentSnapshotStatus::Completed { turns: 3, .. }
        ));
    }

    #[test]
    fn multi_wait_request_round_trips_through_channel() {
        use tokio::sync::{mpsc, oneshot};

        let (tx, mut rx) = mpsc::unbounded_channel::<super::SubagentMultiWaitRequest>();
        let (respond_to, mut response_rx) = oneshot::channel();

        tx.send(super::SubagentMultiWaitRequest {
            subagent_ids: vec!["a".into(), "b".into()],
            mode: super::WaitMode::WaitAll,
            timeout_ms: Some(5000),
            respond_to,
        })
        .unwrap();

        let req = rx.try_recv().unwrap();
        assert_eq!(req.subagent_ids, vec!["a", "b"]);
        assert!(matches!(req.mode, super::WaitMode::WaitAll));
        assert_eq!(req.timeout_ms, Some(5000));

        // Simulate coordinator response: one found, one not
        let snapshots = vec![
            Some(super::SubagentSnapshot {
                subagent_id: "a".into(),
                description: "task a".into(),
                subagent_type: "general-purpose".into(),
                status: super::SubagentSnapshotStatus::Completed {
                    output: "done".into(),
                    tool_calls: 3,
                    turns: 1,
                    worktree_path: None,
                    model: None,
                },
                started_at_epoch_ms: 1000,
                duration_ms: 500,
                persona: None,
            }),
            None,
        ];
        req.respond_to.send(snapshots).unwrap();

        let result = response_rx.try_recv().unwrap();
        let [first, second] = result.as_slice() else {
            panic!("expected two items: {result:?}");
        };
        assert!(first.is_some());
        assert!(first.as_ref().is_some_and(|s| s.status.is_terminal()));
        assert!(second.is_none());
    }

    #[test]
    fn event_sender_wraps_channel_and_delivers_completions() {
        use tokio::sync::{mpsc, oneshot};

        let (tx, mut rx) = mpsc::unbounded_channel::<super::SubagentEvent>();
        let sender = super::SubagentEventSender(tx);

        let (respond_to, mut response_rx) = oneshot::channel();
        sender
            .send(super::SubagentEvent::Completions(
                super::SubagentCompletionsRequest {
                    parent_session_id: None,
                    suppress_ids: vec![],
                    respond_to,
                },
            ))
            .unwrap();

        let event = rx.try_recv().unwrap();
        let req = match event {
            super::SubagentEvent::Completions(r) => r,
            _ => panic!("Expected Completions, got different variant"),
        };
        assert!(req.suppress_ids.is_empty());
        req.respond_to.send(vec![]).unwrap();

        let result = response_rx.try_recv().unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn event_sender_is_clone() {
        use tokio::sync::mpsc;

        let (tx, _rx) = mpsc::unbounded_channel::<super::SubagentEvent>();
        let sender = super::SubagentEventSender(tx);
        let cloned = sender.clone();
        let (respond_to, _) = tokio::sync::oneshot::channel();
        cloned
            .send(super::SubagentEvent::Completions(
                super::SubagentCompletionsRequest {
                    parent_session_id: None,
                    suppress_ids: vec![],
                    respond_to,
                },
            ))
            .unwrap();
    }
}
