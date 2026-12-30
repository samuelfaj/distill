// Modified for Distill by Samuel Fajreldines, 2026.
//! Headless single-turn mode (`grok -p "prompt"`).
//!
//! Runs the agent in-process via `spawn_grok_shell` and drives the ACP lifecycle (init, auth, session, prompt).
//! Streams to stdout and exits via `CancellationToken`.

use crate::app::subagent::{
    SubagentLifecycleEffect, SubagentLifecycleReduction, SubagentLifecycleState,
    SubagentLifecycleTransition,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use agent_client_protocol as acp;
use distill_acp_lib::{AcpAgentTx, AcpClientMessageBox, AcpClientRx, acp_send};
use distill_shell::agent::auth_method::AuthMethodKind;
use distill_shell::agent::config::Config as AgentConfig;
use distill_shell::extensions::memory::MemoryFlushResponse;
use distill_shell::extensions::task::{CancelSubagentRequest, KillTaskRequest};
use distill_shell::sampling::error::{
    RATE_LIMITED_ERROR_CODE, error_detail_from_data, format_rate_limited_user_message,
    is_free_usage_exhausted_error,
};
use distill_shell::sampling::types::{
    REASONING_EFFORT_META_KEY, parse_canonical_effort_token, reasoning_effort_meta_value,
};
use distill_shell::util::config as cli_config;
use distill_telemetry::startup::PendingStartup;

use crate::acp::model_state::{EffortTokenError, ModelState};
use crate::acp::spawn::{AgentShutdownGuard, spawn_grok_shell};
use crate::app::prompt_ack::{PromptAckDeadlines, PromptAckWatch};
use crate::app::worktree_session::{
    WorktreeSpec, create_worktree, new_worktree_id, note_orphaned_worktree,
    resume_session_into_worktree,
};
use crate::best_effort_stderr::eprint_line;
use crate::client_identity::{HEADLESS_CLIENT_TYPE, PAGER_CLIENT_VERSION};
use crate::headless::reducer::{
    Lifecycle, Reducer, SessionContext, StreamEvent, TurnEnd, map_session_update, reducer_for,
};

mod ext_protocol;
mod mcp_init;
mod prompt_ack;
mod reducer;
use ext_protocol::{ExtEvent, handle_ext_notification, reply_headless_ext_method};
use prompt_ack::{abort_unacknowledged_prompt, headless_ack_signal};

mod cli;
pub use cli::{HeadlessPrompt, OutputFormat, parse_json_schema, parse_permission_rules_lenient};
pub(crate) use cli::{ResolvedAgent, resolve_agent_arg};
use cli::{
    apply_agent_flag, parse_cli_agents, parse_comma_list, parse_permission_rules_strict,
    parse_tools_flag,
};

#[derive(Debug, Clone)]
pub struct HeadlessOptions {
    pub session_id: Option<String>,
    pub resume: Option<String>,
    /// Resume was pinned pre-sandbox; materialization must not re-run title selection.
    pub resume_title_pinned: bool,
    pub cwd: Option<PathBuf>,
    pub yolo: bool,
    pub trust: bool,
    pub output_format: OutputFormat,
    /// Emit `stream_event` deltas for `streaming-messages-json`.
    pub include_partial_messages: bool,
    pub json_schema: Option<serde_json::Value>,
    pub model: Option<String>,
    pub rules: Option<String>,
    pub system_prompt_override: Option<String>,
    pub continue_last_session: bool,
    /// Fork on resume/continue (`--fork-session`).
    pub fork_session: bool,
    /// `-w`; `Some("")` is a bare, unlabeled `-w`.
    pub worktree: Option<String>,
    /// `--worktree-ref`; set means a clean checkout of that ref, unset overlays the dirty tree.
    pub worktree_ref: Option<String>,
    pub restore_code: bool,
    pub agent: Option<String>,
    pub agents_json: Option<String>,
    pub cli_tools: Option<String>,
    pub cli_disallowed_tools: Option<String>,
    pub disable_web_search: bool,
    pub allow_rules: Vec<String>,
    pub deny_rules: Vec<String>,
    pub max_turns: Option<u32>,
    pub permission_mode_flag: Option<String>,
    /// Effort token (`--reasoning-effort` / `--effort`); resolved like `/effort` after models load.
    pub reasoning_effort: Option<String>,
    /// Execution mode choice to activate before the prompt; `None` keeps the session's saved choice.
    pub execution_mode: Option<distill_tool_types::ExecutionModeChoice>,
    /// Wait for background tasks to report `task_completed` before exiting (default true).
    pub wait_for_background: bool,
    /// Max time to wait for background work to finish after the first turn ends.
    pub background_wait_timeout: Duration,
    /// After the prompt (or instead of one when resuming), run `x.ai/memory/flush`.
    pub memory_flush: bool,
    /// CLI `--experimental-memory` / `--no-memory` override for the headless agent.
    pub memory_enabled_override: Option<bool>,
}

/// Join the in-process agent first, then reap every process group enrolled in
/// the global scope. `-p` never runs the TUI signal handler, and a detached
/// server can outlive the agent thread, so this is the headless exit hook.
struct HeadlessShutdownGuard {
    agent: Option<AgentShutdownGuard>,
}

impl HeadlessShutdownGuard {
    fn new(
        cancel: CancellationToken,
        thread: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
    ) -> Self {
        Self {
            agent: Some(AgentShutdownGuard::new(cancel, thread)),
        }
    }
}

impl Drop for HeadlessShutdownGuard {
    fn drop(&mut self) {
        self.agent.take();
        distill_tty_utils::global_process_scope().kill_all();
    }
}

struct HeadlessEmitter {
    format: OutputFormat,
    parse_structured_output: bool,
    text_buffer: String,
    thought_buffer: String,
    /// Schema-validated output read from the prompt-response `_meta`.
    structured_output: Option<Result<serde_json::Value, String>>,
    usage: Option<serde_json::Value>,
    /// Reducer for the streaming formats; `None` for `plain`/`json`.
    reducer: Option<Box<dyn Reducer>>,
    /// Set when the prompt is sent; `result.duration_ms` on the terminal line is measured from it.
    prompt_started: Option<Instant>,
    out: std::io::Stdout,
    /// Latched once stdout is unwritable so later writes are dropped instead of panicking.
    output_closed: bool,
    /// First hard stdout IO error (not a broken pipe), surfaced so the process exits non-zero.
    write_error: Option<std::io::Error>,
}

impl HeadlessEmitter {
    fn new(format: OutputFormat, parse_structured_output: bool) -> Self {
        Self {
            format,
            parse_structured_output,
            text_buffer: String::new(),
            thought_buffer: String::new(),
            structured_output: None,
            usage: None,
            reducer: reducer_for(format),
            prompt_started: None,
            out: std::io::stdout(),
            output_closed: false,
            write_error: None,
        }
    }

    /// Checked write to stdout: broken pipe latches a clean stop, any other error is latched and returned.
    fn write_out(&mut self, bytes: &[u8], flush: bool) -> std::io::Result<()> {
        if self.output_closed {
            return Ok(());
        }
        use std::io::Write as _;
        let result = {
            let mut handle = self.out.lock();
            handle
                .write_all(bytes)
                .and_then(|()| if flush { handle.flush() } else { Ok(()) })
        };
        self.record_write_result(result)
    }

    /// Fold a write result into the latches: broken pipe is a clean stop, any other error is surfaced.
    fn record_write_result(&mut self, result: std::io::Result<()>) -> std::io::Result<()> {
        let Err(e) = result else {
            return Ok(());
        };
        self.output_closed = true;
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            tracing::debug!("headless: stdout closed (broken pipe); halting output");
            return Ok(());
        }
        tracing::error!(error = %e, "headless: stdout write failed; halting output");
        if self.write_error.is_none() {
            self.write_error = Some(std::io::Error::new(e.kind(), e.to_string()));
        }
        Err(e)
    }

    /// Take the latched hard stdout error, if any.
    fn take_output_error(&mut self) -> Option<std::io::Error> {
        self.write_error.take()
    }

    /// Emit one compact NDJSON wire line plus newline.
    fn emit_line(&mut self, line: &serde_json::Value) {
        let mut buf = line.to_string();
        buf.push('\n');
        let _ = self.write_out(buf.as_bytes(), false);
    }

    /// Mark the wall-clock start of the run for `result.duration_ms`.
    fn mark_prompt_started(&mut self) {
        self.prompt_started = Some(Instant::now());
    }

    fn duration_ms(&self) -> u64 {
        self.prompt_started
            .map_or(0, |t| t.elapsed().as_millis() as u64)
    }

    /// Emit the reducer preamble once the session context is known.
    fn begin_session(&mut self, ctx: SessionContext) {
        let Some(reducer) = self.reducer.as_mut() else {
            return;
        };
        let lines = reducer.begin(ctx);
        self.emit_lines(lines);
    }

    /// Emit a batch of NDJSON wire lines produced by the reducer.
    fn emit_lines(&mut self, lines: Vec<serde_json::Value>) {
        for line in lines {
            self.emit_line(&line);
        }
    }

    /// Render an `x.ai/*` lifecycle notification for the active format.
    fn on_lifecycle(&mut self, event: Lifecycle) {
        match self.format {
            OutputFormat::Plain => eprint_line(&event.plain_message()),
            OutputFormat::Json => {}
            OutputFormat::StreamingJson | OutputFormat::StreamingMessagesJson => {
                self.reduce_and_emit(StreamEvent::Lifecycle(event));
            }
        }
    }

    /// Fold one event through the reducer and emit its lines; a no-op for `plain`/`json`.
    fn reduce_and_emit(&mut self, event: StreamEvent) {
        let Some(reducer) = self.reducer.as_mut() else {
            return;
        };
        let lines = reducer.reduce(event);
        self.emit_lines(lines);
    }

    /// Schema output for a terminal line: `Ok`, `Err`, or `None` when not requested.
    fn resolved_structured_output(&self) -> Option<Result<serde_json::Value, String>> {
        if !self.parse_structured_output {
            return None;
        }
        Some(
            self.structured_output
                .clone()
                .unwrap_or_else(|| Err("model did not produce structured output".to_string())),
        )
    }

    /// Read structured output (or its error) from the prompt-response `_meta`.
    fn set_structured_output_from_meta(&mut self, meta: Option<&acp::Meta>) {
        if !self.parse_structured_output {
            return;
        }
        let Some(meta) = meta else { return };
        if let Some(err) = meta.get("structuredOutputError").and_then(|v| v.as_str()) {
            self.structured_output = Some(Err(err.to_string()));
        } else if let Some(value) = meta.get("structuredOutput") {
            self.structured_output = Some(Ok(value.clone()));
        }
    }

    fn set_usage_from_meta(&mut self, meta: Option<&acp::Meta>) {
        let Some(meta) = meta else { return };
        self.usage = meta.get("usage").cloned();
    }

    /// The turn outcome the shell attached to the prompt's usage, as one line.
    fn turn_outcome_line(&self) -> Option<String> {
        let outcome = self.usage.as_ref()?.get("turnOutcome")?.clone();
        serde_json::from_value::<distill_shell::extensions::notification::TurnOutcomeRecord>(
            outcome,
        )
        .ok()
        .map(|outcome| outcome.summary_line())
    }

    fn on_text_chunk(&mut self, text: &str) {
        match self.format {
            OutputFormat::Plain => {
                let _ = self.write_out(text.as_bytes(), true);
            }
            OutputFormat::Json => {
                self.text_buffer.push_str(text);
            }
            OutputFormat::StreamingMessagesJson => {
                self.text_buffer.push_str(text);
                self.reduce_and_emit(StreamEvent::AgentMessage(text.to_string()));
            }
            OutputFormat::StreamingJson => {
                self.reduce_and_emit(StreamEvent::AgentMessage(text.to_string()));
            }
        }
    }

    fn on_thought_chunk(&mut self, text: &str) {
        match self.format {
            OutputFormat::Plain => { /* no-op */ }
            OutputFormat::Json => {
                self.thought_buffer.push_str(text);
            }
            OutputFormat::StreamingJson | OutputFormat::StreamingMessagesJson => {
                self.reduce_and_emit(StreamEvent::AgentThought(text.to_string()));
            }
        }
    }

    fn attach_structured_output(&self, target: &mut serde_json::Value) {
        if !self.parse_structured_output {
            return;
        }
        // Only the agent's validated `_meta` output is trusted; never parse the raw text buffer.
        let result = self
            .structured_output
            .clone()
            .unwrap_or_else(|| Err("model did not produce structured output".to_string()));
        crate::headless::reducer::attach_structured_output(target, Some(result));
    }

    /// Final object for `--output-format json`, including spend fields when present.
    fn build_json_result(
        &self,
        stop_reason: &str,
        session_id: &str,
        request_id: &str,
    ) -> serde_json::Value {
        let mut result = serde_json::json!({
            "text": self.text_buffer,
            "stopReason": stop_reason,
            "sessionId": session_id,
            "requestId": request_id
        });
        if !self.thought_buffer.is_empty()
            && let Some(obj) = result.as_object_mut()
        {
            obj.insert(
                "thought".into(),
                serde_json::Value::String(self.thought_buffer.clone()),
            );
        }
        if let Some(usage) = &self.usage {
            attach_result_usage(&mut result, usage);
        }
        self.attach_structured_output(&mut result);
        result
    }

    fn on_end(&mut self, stop_reason: &str, session_id: &str, request_id: &str) {
        match self.format {
            OutputFormat::Plain => {
                let _ = self.write_out(b"\n", false);
                if let Some(line) = self.turn_outcome_line() {
                    eprint_line(&line);
                }
            }
            OutputFormat::Json => {
                let result = self.build_json_result(stop_reason, session_id, request_id);
                let mut rendered =
                    serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string());
                rendered.push('\n');
                let _ = self.write_out(rendered.as_bytes(), false);
            }
            OutputFormat::StreamingJson | OutputFormat::StreamingMessagesJson => {
                let usage = self.usage.clone();
                let structured_output = self.resolved_structured_output();
                let result_text = self.text_buffer.clone();
                let duration_ms = self.duration_ms();
                let lines = self.reducer.as_mut().map(|reducer| {
                    let end = TurnEnd {
                        stop_reason,
                        session_id,
                        request_id,
                        usage: usage.as_ref(),
                        structured_output,
                        result_text: result_text.as_str(),
                        duration_ms,
                    };
                    reducer.finish(&end)
                });
                if let Some(lines) = lines {
                    self.emit_lines(lines);
                }
            }
        }
    }

    /// Emit the max turns marker for the active format.
    fn on_max_turns(&mut self) {
        match self.format {
            OutputFormat::Plain => eprint_line("Max turns reached"),
            // Conveyed by `stopReason` in the terminal JSON and result.
            OutputFormat::Json => {}
            OutputFormat::StreamingJson | OutputFormat::StreamingMessagesJson => {
                let lines = self.reducer.as_mut().map(|reducer| reducer.max_turns());
                if let Some(lines) = lines {
                    self.emit_lines(lines);
                }
            }
        }
    }

    /// Emit the terminal error; `stop_reason_override` stamps a Messages stop reason (e.g. `max_tokens`).
    fn on_error(&mut self, message: &str, stop_reason_override: Option<&str>) {
        match self.format {
            OutputFormat::Plain => eprint_line(message),
            OutputFormat::Json => {
                let mut err = serde_json::json!({"type":"error","message": message});
                if let Some(usage) = &self.usage {
                    attach_result_usage(&mut err, usage);
                }
                self.emit_line(&err);
            }
            OutputFormat::StreamingJson | OutputFormat::StreamingMessagesJson => {
                let usage = self.usage.clone();
                let duration_ms = self.duration_ms();
                let lines = self.reducer.as_mut().map(|reducer| {
                    reducer.error(message, usage.as_ref(), duration_ms, stop_reason_override)
                });
                if let Some(lines) = lines {
                    self.emit_lines(lines);
                }
            }
        }
    }
}

pub(crate) fn attach_result_usage(result: &mut serde_json::Value, usage: &serde_json::Value) {
    distill_shell::extensions::notification::attach_result_usage_fail_closed(result, usage);
}

/// Snake_case wire token for an ACP stop reason.
fn stop_reason_wire(reason: acp::StopReason) -> String {
    match reason {
        acp::StopReason::EndTurn => "end_turn",
        acp::StopReason::MaxTokens => "max_tokens",
        acp::StopReason::MaxTurnRequests => "max_turn_requests",
        acp::StopReason::Refusal => "refusal",
        acp::StopReason::Cancelled => "cancelled",
        // Fail loud on an unknown future variant, then degrade to `end_turn`.
        other => {
            tracing::warn!(
                stop_reason = ?other,
                "headless: unknown ACP StopReason; defaulting wire token to end_turn"
            );
            "end_turn"
        }
    }
    .to_string()
}

fn auto_respond_to_permissions(
    args: &acp::RequestPermissionRequest,
    option_kinds: &[acp::PermissionOptionKind],
) -> Option<acp::RequestPermissionResponse> {
    for &option_kind in option_kinds {
        for option in &args.options {
            if option.kind == option_kind {
                return Some(acp::RequestPermissionResponse::new(
                    acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
                        option.option_id.clone(),
                    )),
                ));
            }
        }
    }
    None
}

/// Use an available non-interactive credential without making provider login a
/// prerequisite for the harness. The selected model resolves its own credentials.
async fn authenticate(
    acp_tx: &AcpAgentTx,
    auths: &[acp::AuthMethod],
    default_auth_method_id: Option<&acp::AuthMethodId>,
) -> anyhow::Result<bool> {
    let Some(method_id) = crate::acp::select_eager_auth_method(auths, default_auth_method_id)
    else {
        return Ok(false);
    };
    let kind = AuthMethodKind::from_id(&method_id);
    if kind.needs_interactive_login() {
        return Ok(false);
    }
    let is_api_key_auth = kind.is_api_key();
    let _resp: acp::AuthenticateResponse = acp_send(
        acp::AuthenticateRequest::new(method_id)
            .meta(serde_json::json!({"headless": true}).as_object().cloned()),
        acp_tx,
    )
    .await?;
    Ok(is_api_key_auth)
}

fn build_headless_init_request(
    rules: Option<&str>,
    system_prompt_override: Option<&str>,
) -> acp::InitializeRequest {
    let mut meta = serde_json::json!({
        "clientType": HEADLESS_CLIENT_TYPE,
        "clientVersion": PAGER_CLIENT_VERSION,
    });
    if let Some(obj) = meta.as_object_mut() {
        if let Some(rules) = rules {
            obj.insert("rules".into(), serde_json::json!(rules));
        }
        if let Some(system_prompt_override) = system_prompt_override {
            obj.insert(
                "systemPromptOverride".into(),
                serde_json::json!(system_prompt_override),
            );
        }
        obj.insert(
            "startupHints".into(),
            serde_json::json!({
                "nonInteractive": true,
                "skipGitStatus": true,
                "skipProjectLayout": true,
            }),
        );
    }

    acp::InitializeRequest::new(acp::ProtocolVersion::V1)
        .client_capabilities(
            acp::ClientCapabilities::new()
                .fs(acp::FileSystemCapabilities::new())
                .terminal(false),
        )
        .meta(meta.as_object().cloned())
}

#[derive(Debug)]
struct OpenedSession {
    session_id: acp::SessionId,
    models: ModelState,
    /// Directory the session is anchored to (launch cwd, resume `original_cwd`, or fork `write_cwd`).
    cwd: PathBuf,
}

async fn open_session(
    acp_tx: &AcpAgentTx,
    cwd: &Path,
    session_id_flag: Option<&str>,
    restore_code: Option<bool>,
) -> anyhow::Result<OpenedSession> {
    // Sessions open before the agent resolves per-vendor compat; default all-on until it does.
    let mcp_servers =
        cli_config::load_mcp_servers(cwd, &distill_tools::types::compat::CompatConfig::default());

    if let Some(sid) = session_id_flag {
        let try_load: Result<acp::LoadSessionResponse, _> = acp_send(
            acp::LoadSessionRequest::new(acp::SessionId::new(sid.to_string()), cwd.to_path_buf())
                .mcp_servers(mcp_servers.clone())
                .meta({
                    let mut m = acp::Meta::new();
                    m.insert("noReplay".into(), serde_json::Value::Bool(true));
                    if let Some(rc) = restore_code {
                        m.insert("x.ai/restore_code".into(), serde_json::Value::Bool(rc));
                    }
                    Some(m)
                }),
            acp_tx,
        )
        .await;
        if let Ok(resp) = try_load {
            return Ok(OpenedSession {
                session_id: acp::SessionId::new(sid.to_string()),
                models: ModelState::from(resp.models),
                cwd: cwd.to_path_buf(),
            });
        }
        anyhow::bail!("Session does not exist");
    }

    // Fresh `-p` sessions persist as headless so `/resume` keeps them off its default pages; the load path above never restamps
    let mut meta = serde_json::json!({ "sessionKind": "headless" })
        .as_object()
        .cloned();
    crate::app::session_startup::stamp_phase_traceparent(&mut meta);
    let new_resp: acp::NewSessionResponse = acp_send(
        acp::NewSessionRequest::new(cwd.to_path_buf())
            .mcp_servers(mcp_servers)
            .meta(meta),
        acp_tx,
    )
    .await?;
    Ok(OpenedSession {
        session_id: new_resp.session_id,
        models: ModelState::from(new_resp.models),
        cwd: cwd.to_path_buf(),
    })
}

async fn open_session_with_id(
    acp_tx: &AcpAgentTx,
    cwd: &Path,
    session_id: &str,
) -> anyhow::Result<OpenedSession> {
    let cwd_str = cwd.to_string_lossy();
    crate::app::session_startup::ensure_session_id_available(session_id, &cwd_str)?;
    let mcp_servers =
        cli_config::load_mcp_servers(cwd, &distill_tools::types::compat::CompatConfig::default());
    let mut meta = serde_json::json!({ "sessionId": session_id, "sessionKind": "headless" })
        .as_object()
        .cloned();
    crate::app::session_startup::stamp_phase_traceparent(&mut meta);
    let new_resp: acp::NewSessionResponse = acp_send(
        acp::NewSessionRequest::new(cwd.to_path_buf())
            .mcp_servers(mcp_servers)
            .meta(meta),
        acp_tx,
    )
    .await?;
    Ok(OpenedSession {
        session_id: new_resp.session_id,
        models: ModelState::from(new_resp.models),
        cwd: cwd.to_path_buf(),
    })
}

async fn fork_then_open(
    acp_tx: &AcpAgentTx,
    launch_cwd: &Path,
    parent_id: &str,
    parent_cwd: Option<&Path>,
    new_id: Option<&str>,
    restore_code: Option<bool>,
) -> anyhow::Result<OpenedSession> {
    use crate::app::session_startup::{
        ForkSessionKind, effective_fork_new_cwd, ensure_session_id_available, fork_response_error,
        fork_response_new_session_id, fork_session_params, parent_session_is_worktree,
    };
    let launch_cwd_str = launch_cwd.to_string_lossy().into_owned();
    // Match interactive: child lands under the parent session cwd, not the launch cwd.
    let new_cwd_str = effective_fork_new_cwd(&launch_cwd_str, parent_cwd);
    let write_cwd = PathBuf::from(&new_cwd_str);
    if let Some(nid) = new_id {
        ensure_session_id_available(nid, &new_cwd_str)?;
    }
    let parent_is_worktree = parent_session_is_worktree(parent_id, &write_cwd);
    let mut payload = fork_session_params(
        parent_id,
        &write_cwd,
        new_id,
        parent_is_worktree,
        ForkSessionKind::Fork,
    );
    // Shared helper stamps `fork` for interactive `/fork`
    // `-p` children must stay headless: the load path below never restamps
    if let Some(obj) = payload.as_object_mut() {
        obj.insert(
            "sessionKind".into(),
            serde_json::Value::String("headless".into()),
        );
    }
    let fork_params = serde_json::value::to_raw_value(&payload)
        .map_err(|e| anyhow::anyhow!("serialize fork params: {e}"))?;
    let req = acp::ExtRequest::new("x.ai/session/fork", fork_params.into());
    let resp = acp_send(req, acp_tx).await?;
    if let Some(err) = fork_response_error(resp.0.get()) {
        anyhow::bail!("fork failed: {err}");
    }
    let child = fork_response_new_session_id(resp.0.get())
        .ok_or_else(|| anyhow::anyhow!("fork response missing newSessionId"))?;
    match open_session(acp_tx, &write_cwd, Some(&child), restore_code).await {
        Ok(opened) => Ok(opened),
        Err(e) => Err(anyhow::anyhow!(
            "fork succeeded as {child} but load failed: {e}"
        )),
    }
}

/// Mirrors `Effect::CreateWorktreeSession`. A `-s` UUID also names the worktree, and
/// `open_session_with_id` checks its availability under the worktree cwd, which is why
/// `materialize_startup_for_cwd` skipped that check when `has_worktree` is set.
async fn open_session_in_new_worktree(
    acp_tx: &AcpAgentTx,
    cwd: &Path,
    spec: &WorktreeSpec,
    session_id: Option<&str>,
) -> anyhow::Result<OpenedSession> {
    let created = create_worktree(acp_tx, cwd, spec, &new_worktree_id(session_id))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    tracing::info!(
        worktree = %created.worktree_root.display(),
        session_cwd = %created.session_cwd.display(),
        copy_mode = ?spec.copy_mode(),
        "headless: worktree created"
    );
    let opened = match session_id {
        Some(sid) => open_session_with_id(acp_tx, &created.session_cwd, sid).await,
        None => open_session(acp_tx, &created.session_cwd, None, None).await,
    };
    opened.map_err(|e| {
        anyhow::anyhow!(
            "{}",
            note_orphaned_worktree(&e.to_string(), &created.worktree_root)
        )
    })
}

/// Mirrors the `load_session_id` branch of `Effect::CreateWorktreeSession`: the agent creates the
/// worktree and restores into it, then the session is loaded at the cwd it reports.
async fn resume_session_in_new_worktree(
    acp_tx: &AcpAgentTx,
    cwd: &Path,
    spec: &WorktreeSpec,
    session_id: &str,
    restore_code: Option<bool>,
    local_miss: bool,
) -> anyhow::Result<OpenedSession> {
    let resumed = resume_session_into_worktree(
        acp_tx,
        cwd,
        spec,
        session_id,
        restore_code,
        local_miss.then_some(session_id),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    tracing::info!(
        session_id = %resumed.session_id,
        worktree = %resumed.worktree_root.display(),
        session_cwd = %resumed.session_cwd.display(),
        code_restored = resumed.code_restored,
        "headless: session resumed into worktree"
    );
    // resume_session already restored code; asking again on load would redo it.
    open_session(
        acp_tx,
        &resumed.session_cwd,
        Some(&resumed.session_id),
        None,
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "{}",
            note_orphaned_worktree(&e.to_string(), &resumed.worktree_root)
        )
    })
}

/// Apply `-m` / effort after session open.
/// Effort is soft-ignored on a non-supporting model (still applying `-m`) but hard-fails on a genuinely unknown token.
async fn apply_headless_model_and_effort(
    acp_tx: &AcpAgentTx,
    session_id: &acp::SessionId,
    models: &ModelState,
    model_name: Option<&str>,
    effort_token: Option<&str>,
) -> anyhow::Result<()> {
    if model_name.is_none() && effort_token.is_none() {
        return Ok(());
    }

    let model_id = if let Some(name) = model_name {
        models
            .resolve_by_name_or_id(name)
            .unwrap_or_else(|| acp::ModelId::new(name))
    } else {
        models.current.clone().ok_or_else(|| {
            anyhow::anyhow!("--effort/--reasoning-effort: no active model to apply effort to")
        })?
    };

    let effort = match effort_token {
        None => None,
        // Pre-catalog: canonical tokens are already stamped; remapped menu ids can't resolve yet.
        Some(token) if models.available.is_empty() => {
            if parse_canonical_effort_token(token).is_none() {
                anyhow::bail!(
                    "--effort/--reasoning-effort: unknown effort level '{token}' \
                     (model catalog unavailable; remapped menu ids require a loaded catalog)"
                );
            }
            None
        }
        Some(token) => match models.resolve_effort_for_model(&model_id, token) {
            Ok(effort) => Some(effort),
            Err(EffortTokenError::Unsupported) => {
                tracing::warn!(
                    model = %model_id.0,
                    token,
                    "--effort/--reasoning-effort: model does not support reasoning effort; ignoring"
                );
                None
            }
            Err(err) => anyhow::bail!("--effort/--reasoning-effort: {}", err.message()),
        },
    };

    if model_name.is_none() && effort.is_none() {
        return Ok(());
    }

    let meta = effort.map(|eff| {
        let mut m = acp::Meta::new();
        m.insert(
            REASONING_EFFORT_META_KEY.to_string(),
            reasoning_effort_meta_value(eff),
        );
        m
    });

    acp_send(
        acp::SetSessionModelRequest::new(session_id.clone(), model_id.clone()).meta(meta),
        acp_tx,
    )
    .await
    .map_err(|e| {
        if let Some(name) = model_name {
            anyhow::anyhow!(
                "Couldn't set model '{}': {}. Run 'grok models' to see available models.",
                name,
                e
            )
        } else {
            anyhow::anyhow!("Couldn't apply reasoning effort: {e}")
        }
    })?;
    tracing::debug!(
        model_id = %model_id.0,
        effort = ?effort,
        "headless: model/effort set"
    );
    Ok(())
}

/// Startup-materialization context for headless (`-p`) runs; never chat mode.
fn headless_materialize_ctx(
    resume_title_pinned: bool,
    restore_code: bool,
    has_worktree: bool,
) -> crate::app::session_startup::MaterializeCtx {
    crate::app::session_startup::MaterializeCtx {
        has_worktree,
        allow_remote_restore:
            crate::app::session_startup::MaterializeCtx::default_allow_remote_restore(),
        chat_mode: false,
        title_resolution: if resume_title_pinned {
            crate::app::session_startup::TitleResolution::PinnedPreSandbox
        } else {
            crate::app::session_startup::TitleResolution::Allowed
        },
        restore_code,
        recent_session_selection: crate::app::session_startup::RecentSessionSelection::Any,
        restore_progress_on_stdout: false,
    }
}

/// Keep activation and prompt transmission in one ordered ACP path. An activation
/// failure must never silently run the requested comparison in a different mode.
async fn send_headless_prompt(
    acp_tx: &AcpAgentTx,
    request: acp::PromptRequest,
    choice: Option<distill_tool_types::ExecutionModeChoice>,
) -> distill_acp_lib::AcpResult<acp::PromptResponse> {
    if let Some(choice) = choice {
        let label = choice.label();
        let params = serde_json::value::to_raw_value(&serde_json::json!({
            "sessionId": request.session_id.0.as_ref(),
            "mode": choice,
        }))
        .map_err(|e| distill_acp_lib::acp_internal_error(format!("{label} activation: {e}")))?;
        let response: acp::ExtResponse = acp_send(
            acp::ExtRequest::new(
                "x.ai/session/execution_mode/set",
                params.into(),
            ),
            acp_tx,
        )
        .await?;
        let response: serde_json::Value = serde_json::from_str(response.0.get()).map_err(|e| {
            distill_acp_lib::acp_internal_error(format!("{label} activation: {e}"))
        })?;
        let confirmed = response.get("choice").or_else(|| response.get("mode"));
        if confirmed != Some(&serde_json::json!(choice)) {
            return Err(distill_acp_lib::acp_internal_error(
                format!("{label} activation did not confirm the requested mode"),
            ));
        }
        eprint_line(&format!(
            "{label} enabled for session {}",
            request.session_id.0
        ));
    }
    acp_send(request, acp_tx).await
}

/// Failed headless run that carries the process exit code a supervising script acts on.
#[derive(Debug)]
pub struct HeadlessExit {
    pub code: i32,
    message: String,
}

impl std::fmt::Display for HeadlessExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HeadlessExit {}

/// Exit code for a failed turn: a supervisor retries rate limits, re-authenticates on 401, and stops on quota exhaustion.
pub fn exit_code_for_turn_error(err: &acp::Error) -> i32 {
    let status = error_http_status(err);
    let detail = err.data.as_ref().and_then(error_detail_from_data);
    if detail.as_deref().is_some_and(is_free_usage_exhausted_error) || status == Some(402) {
        4
    } else if i32::from(err.code) == RATE_LIMITED_ERROR_CODE || status == Some(429) {
        75
    } else if i32::from(err.code) == i32::from(acp::Error::auth_required().code)
        || status == Some(401)
    {
        77
    } else {
        1
    }
}

/// HTTP status for an ACP turn error: explicit `http_status` first, then a 4xx/5xx status in the message text.
fn error_http_status(err: &acp::Error) -> Option<u16> {
    if let Some(data) = err.data.as_ref() {
        if let Some(status) = data.get("http_status").and_then(|v| v.as_u64()) {
            return u16::try_from(status).ok();
        }
        let from_text = data
            .get("message")
            .and_then(|v| v.as_str())
            .and_then(crate::app::error_display::parse_http_status)
            .or_else(|| {
                data.as_str()
                    .and_then(crate::app::error_display::parse_http_status)
            });
        if from_text.is_some() {
            return from_text;
        }
    }
    crate::app::error_display::parse_http_status(&err.message)
}

/// Run a headless single-turn prompt: spawn the agent, drive the ACP lifecycle, stream to stdout.
pub async fn run_single_turn(
    prompt: Option<HeadlessPrompt>,
    verbatim: bool,
    options: HeadlessOptions,
) -> Result<()> {
    // Stamp proxy requests as headless before the agent issues its first request.
    distill_shell::http::set_process_client_mode_headless();

    let cwd = match options.cwd {
        None => std::env::current_dir()?,
        Some(ref p) => dunce::canonicalize(p)?,
    };

    let mut emitter = HeadlessEmitter::new(options.output_format, options.json_schema.is_some());

    if options.include_partial_messages
        && options.output_format != OutputFormat::StreamingMessagesJson
    {
        eprint_line(
            "warning: --include-partial-messages only affects --output-format streaming-messages-json; ignoring it",
        );
    }

    let t_spawn = Instant::now();
    let raw_config = distill_shell::config::load_effective_config().map_err(|e| HeadlessExit {
        code: 78,
        message: format!("Failed to load config: {e}"),
    })?;
    let mut agent_config =
        AgentConfig::new_from_toml_cfg(&raw_config).map_err(|e| HeadlessExit {
            code: 78,
            message: format!("Failed to create agent config: {e}"),
        })?;

    // Only canonical tokens are stamped early; remapped menu ids need the post-session catalog resolve below
    if let Some(ref token) = options.reasoning_effort
        && let Some(effort) = parse_canonical_effort_token(token)
    {
        agent_config.reasoning_effort_override = Some(effort);
    }
    // Stamp `-m` early so the initial system prompt uses it, not a later SetSessionModel.
    if let Some(ref model) = options.model {
        agent_config.default_model_override = Some(model.clone());
    }

    agent_config.resolve_runtime_fields(&distill_shell::agent::config::RuntimeResolutionContext {
        raw_config: &raw_config,
        remote_settings: None,
        is_headless: true,
        cli_subagents: None,
        cli_web_search_model: None,
        cli_session_summary_model: None,
        memory_enabled_override: options.memory_enabled_override,
        disable_web_search: options.disable_web_search,
        todo_gate: false,
        laziness_debug_log: None,
        storage_mode: None,
    });

    agent_config.mode = distill_shell::agent::config::AgentMode::Headless;
    agent_config.default_yolo_mode = options.yolo;
    agent_config.default_auto_mode = distill_shell::util::config::effective_auto_for_launch(
        options.yolo,
        options.permission_mode_flag.as_deref(),
        None,
        distill_shell::util::config::PermissionMode::Ask,
    );

    apply_agent_flag(&options.agent, &mut agent_config);

    if let Some(ref json) = options.agents_json {
        agent_config.cli_agents = parse_cli_agents(json)?;
    }

    agent_config.cli_agent_overrides = distill_shell::agent::config::CliAgentOverrides {
        tools: parse_tools_flag(options.cli_tools.as_deref()),
        disallowed_tools: parse_comma_list(options.cli_disallowed_tools.as_deref()),
        permission_rules: parse_permission_rules_strict(&options.allow_rules, &options.deny_rules)?,
        max_turns: options.max_turns,
        permission_mode: options
            .permission_mode_flag
            .as_deref()
            .map(|s| {
                serde_json::from_value(serde_json::Value::String(s.to_string()))
                    .map_err(|e| anyhow::anyhow!("--permission-mode: invalid value: {e}"))
            })
            .transpose()?,
    };

    if options.trust {
        use distill_workspace::folder_trust::{grant_folder_trust, report_cli_trust_grant};
        report_cli_trust_grant(&grant_folder_trust(&cwd));
    }

    let cancel = CancellationToken::new();
    let memory_config = agent_config.memory_config.clone();
    let mut pending_startup = Some(PendingStartup::new());
    let timer = distill_telemetry::startup::begin(crate::acp::Owner::Client);
    let mut report_startup_failure = |timer: &crate::acp::StartupTimer| {
        timer.emit_telemetry(
            crate::acp::AgentKind::Embedded,
            crate::acp::StartupOutcome::Error,
            None,
            false,
        );
        PendingStartup::finish_held(&mut pending_startup, crate::acp::StartupOutcome::Error);
    };
    let spawned = match spawn_grok_shell(agent_config, &cancel, memory_config).await {
        Ok(s) => s,
        Err(e) => {
            report_startup_failure(&timer);
            let msg = format!("Couldn't start session: {e}");
            emitter.on_error(&msg, None);
            anyhow::bail!("{msg}");
        }
    };
    let _shutdown_guard = HeadlessShutdownGuard::new(cancel.clone(), Some(spawned.thread_handle));
    let (acp_tx, mut acp_rx) = (spawned.channel.tx, spawned.channel.rx);
    crate::unified_log::init(acp_tx.clone());
    crate::unified_log::info(
        "pager started",
        None,
        Some(serde_json::json!({"mode": "headless"})),
    );
    crate::unified_log::flush();

    let init_req = build_headless_init_request(
        options.rules.as_deref(),
        options.system_prompt_override.as_deref(),
    );
    distill_telemetry::startup::enter(crate::acp::StartupPhase::AcpInitialize);
    let init_resp: acp::InitializeResponse = match acp_send(init_req, &acp_tx).await {
        Ok(r) => r,
        Err(e) => {
            report_startup_failure(&timer);
            let msg = format!("Couldn't initialize: {e}");
            emitter.on_error(&msg, None);
            anyhow::bail!("{msg}");
        }
    };
    tracing::debug!(
        elapsed_ms = t_spawn.elapsed().as_millis() as u64,
        "headless: spawn + initialize complete"
    );

    let t_auth = Instant::now();
    distill_telemetry::startup::enter(crate::acp::StartupPhase::EagerAuth);
    let default_auth_method_id = crate::acp::parse_default_auth_method_id(init_resp.meta.as_ref());
    let is_api_key_auth = match authenticate(
        &acp_tx,
        &init_resp.auth_methods,
        default_auth_method_id.as_ref(),
    )
    .await
    {
        Ok(is_api_key) => is_api_key,
        Err(e) => {
            report_startup_failure(&timer);
            emitter.on_error(&e.to_string(), None);
            return Err(e);
        }
    };
    tracing::debug!(
        elapsed_ms = t_auth.elapsed().as_millis() as u64,
        "headless: authenticate complete"
    );
    // Connect ends here; session phases stay out of the phase histogram.
    timer.emit_telemetry(
        crate::acp::AgentKind::Embedded,
        crate::acp::StartupOutcome::Ok,
        None,
        false,
    );

    use crate::app::session_startup::{self, MaterializedStartup, SessionStartupFlags};
    let has_resume_id = options.resume.as_deref().filter(|s| !s.is_empty());
    let resume_most_recent = options.resume.as_deref() == Some("");
    let worktree =
        WorktreeSpec::from_cli(options.worktree.as_deref(), options.worktree_ref.as_deref());
    let intent = session_startup::session_startup_intent_from_flags(SessionStartupFlags {
        session_id: options.session_id.as_deref(),
        resume_session_id: has_resume_id,
        resume_most_recent,
        continue_last_session: options.continue_last_session,
        fork_session: options.fork_session,
        has_worktree: worktree.is_some(),
    })
    .map_err(|e| anyhow::anyhow!("{e}"))
    .inspect_err(|_| {
        PendingStartup::finish_held(&mut pending_startup, crate::acp::StartupOutcome::Error);
    })?;

    let cwd_str = cwd.to_string_lossy().to_string();
    let materialized = session_startup::materialize_startup_for_cwd(
        headless_materialize_ctx(
            options.resume_title_pinned,
            options.restore_code,
            worktree.is_some(),
        ),
        intent,
        &cwd_str,
    )
    .await
    .inspect_err(|_| {
        PendingStartup::finish_held(&mut pending_startup, crate::acp::StartupOutcome::Error);
    })?;

    let restore_code = match &materialized {
        MaterializedStartup::Resume {
            suppress_code_restore: true,
            ..
        }
        | MaterializedStartup::Fork {
            suppress_code_restore: true,
            ..
        } => Some(false),
        _ => options.restore_code.then_some(true),
    };
    let t_session = Instant::now();
    distill_telemetry::startup::enter(crate::acp::StartupPhase::SessionCreate);
    let opened = match (materialized, worktree.as_ref()) {
        (MaterializedStartup::NewAuto, Some(spec)) => {
            open_session_in_new_worktree(&acp_tx, &cwd, spec, None).await
        }
        (MaterializedStartup::NewWithId { session_id }, Some(spec)) => {
            open_session_in_new_worktree(&acp_tx, &cwd, spec, Some(&session_id)).await
        }
        (
            MaterializedStartup::Resume {
                session_id,
                deferred_local_miss,
                ..
            },
            Some(spec),
        ) => {
            resume_session_in_new_worktree(
                &acp_tx,
                &cwd,
                spec,
                &session_id,
                restore_code,
                deferred_local_miss,
            )
            .await
        }
        (MaterializedStartup::NewAuto, None) => open_session(&acp_tx, &cwd, None, None).await,
        (MaterializedStartup::NewWithId { session_id }, None) => {
            open_session_with_id(&acp_tx, &cwd, &session_id).await
        }
        (
            MaterializedStartup::Resume {
                session_id,
                original_cwd,
                ..
            },
            None,
        ) => {
            let load_cwd = original_cwd.as_deref().unwrap_or(cwd.as_path());
            open_session(&acp_tx, load_cwd, Some(session_id.as_str()), restore_code).await
        }
        // Fork with `-w` never reaches here; the intent check above refuses it.
        (
            MaterializedStartup::Fork {
                parent_session_id,
                parent_cwd,
                new_session_id,
                ..
            },
            _,
        ) => {
            fork_then_open(
                &acp_tx,
                &cwd,
                &parent_session_id,
                parent_cwd.as_deref(),
                new_session_id.as_deref(),
                restore_code,
            )
            .await
        }
    };
    let OpenedSession {
        session_id,
        models: session_models,
        cwd: session_cwd,
    } = match opened {
        Ok(v) => v,
        Err(e) => {
            PendingStartup::finish_held(&mut pending_startup, crate::acp::StartupOutcome::Error);
            let msg = format!("Couldn't create session: {e}");
            emitter.on_error(&msg, None);
            anyhow::bail!("{msg}");
        }
    };
    PendingStartup::finish_held(&mut pending_startup, crate::acp::StartupOutcome::Ok);
    tracing::debug!(
        elapsed_ms = t_session.elapsed().as_millis() as u64,
        session_id = %session_id.0,
        "headless: open_session complete"
    );

    let track_active = std::env::var("GROK_TRACK_HEADLESS").is_ok();
    if track_active {
        let _ = distill_active_sessions::register(distill_active_sessions::ActiveSession::new(
            session_id.clone(),
            std::process::id(),
            cwd.display().to_string(),
        ));
    }

    // Seed the reducer's session context BEFORE applying model/effort so a later failure carries it.
    {
        let mcp_servers = if options.output_format == OutputFormat::StreamingMessagesJson {
            mcp_init::resolve_mcp_servers_for_init(&acp_tx, &session_id, &session_cwd).await
        } else {
            Vec::new()
        };
        let model = options
            .model
            .clone()
            .or_else(|| session_models.current_model_id_str().map(str::to_string));
        let permission_mode = options
            .permission_mode_flag
            .clone()
            .or_else(|| options.yolo.then(|| "bypassPermissions".to_string()));
        emitter.begin_session(SessionContext {
            session_id: session_id.0.to_string(),
            model,
            cwd: session_cwd.to_string_lossy().to_string(),
            permission_mode,
            mcp_servers,
            include_partial_messages: options.include_partial_messages,
            api_key_auth: is_api_key_auth,
            context_window: session_models.get_context_window(),
        });
    }

    // One bounded catalog read covers what the session catalog cannot resolve.
    let effort_unresolved = |token: &str| {
        if parse_canonical_effort_token(token).is_some() {
            return false;
        }
        let target = options
            .model
            .as_deref()
            .and_then(|m| session_models.resolve_by_name_or_id(m))
            .or_else(|| session_models.current.clone());
        match target {
            Some(model_id) => matches!(
                session_models.resolve_effort_for_model(&model_id, token),
                Err(EffortTokenError::UnknownToken { .. } | EffortTokenError::NoActiveModel)
            ),
            None => true,
        }
    };
    let needs_fresh_catalog = options
        .model
        .as_deref()
        .is_some_and(|m| session_models.resolve_by_name_or_id(m).is_none())
        || options
            .reasoning_effort
            .as_deref()
            .is_some_and(effort_unresolved);
    let session_models = if needs_fresh_catalog {
        match distill_shell::cli_models::fetch_model_state(&acp_tx).await {
            Ok(state) => ModelState::from(Some(state)),
            Err(e) => {
                tracing::warn!(error = %e, "headless: model catalog refresh failed; using session state");
                session_models
            }
        }
    } else {
        session_models
    };

    if let Err(e) = apply_headless_model_and_effort(
        &acp_tx,
        &session_id,
        &session_models,
        options.model.as_deref(),
        options.reasoning_effort.as_deref(),
    )
    .await
    {
        let msg = e.to_string();
        emitter.on_error(&msg, None);
        anyhow::bail!("{msg}");
    }

    let t_prompt = Instant::now();
    emitter.mark_prompt_started();
    let mut ttf_logged = false;
    let ack_deadlines = PromptAckDeadlines::from_process_env();
    let (prompt_fut, mut prompt_ack) = match prompt {
        Some(prompt) => {
            let prompt_blocks = prompt.into_content_blocks();
            let mut meta = serde_json::Map::new();
            if verbatim {
                meta.insert("verbatim".to_string(), serde_json::Value::Bool(true));
            }
            if let Some(ref schema) = options.json_schema {
                meta.insert("outputSchema".to_string(), schema.clone());
            }
            meta.insert(
                "screenMode".to_string(),
                serde_json::Value::String("headless".to_string()),
            );
            // The shell echoes this id on every notification for the prompt; the acknowledgment watch keys on it
            let prompt_id = uuid::Uuid::new_v4().to_string();
            meta.insert(
                "promptId".to_string(),
                serde_json::Value::String(prompt_id.clone()),
            );
            let request =
                acp::PromptRequest::new(session_id.clone(), prompt_blocks).meta(Some(meta));
            (
                Some(Box::pin(send_headless_prompt(
                    &acp_tx,
                    request,
                    options.execution_mode,
                ))),
                Some(PromptAckWatch::new(prompt_id, Instant::now())),
            )
        }
        None => (None, None),
    };
    let mut prompt_result = None;
    // Tracked regardless of wait_for_background so the exit reaper always sees running work.
    let mut pending_bg: HashSet<BackgroundWork> = HashSet::new();
    let mut background_lifecycle = BackgroundLifecycleState::default();
    let mut prompt_done_at: Option<Instant> = None;
    // On mid-turn channel close, break (not bail) so the exit path still drains and reaps.
    let mut connection_closed = false;
    // The shell never acknowledged the prompt; exit-path awaits on it must stay bounded.
    let mut prompt_unacknowledged = false;

    if let Some(mut prompt_fut) = prompt_fut {
        loop {
            if emitter.write_error.is_some() {
                tracing::warn!("headless: stdout write failed; stopping the stream loop");
                break;
            }
            // Drain buffered ACP first: PromptResponse can complete while task_backgrounded is still queued.
            if options.wait_for_background && prompt_result.is_some() && pending_bg.is_empty() {
                drain_pending_acp_messages(
                    &mut acp_rx,
                    &mut emitter,
                    t_prompt,
                    &mut ttf_logged,
                    options.yolo,
                    &mut pending_bg,
                    &mut background_lifecycle,
                );
                if pending_bg.is_empty() {
                    tracing::debug!("headless: no pending background tasks, exiting");
                    break;
                }
            }

            if options.wait_for_background
                && let Some(done_at) = prompt_done_at
                && done_at.elapsed() >= options.background_wait_timeout
            {
                tracing::warn!(
                    pending_bg = pending_bg.len(),
                    timeout_secs = options.background_wait_timeout.as_secs(),
                    "headless: background wait timed out, exiting"
                );
                break;
            }

            let timeout_deadline = if options.wait_for_background
                && prompt_result.is_some()
                && !pending_bg.is_empty()
                && let Some(done_at) = prompt_done_at
            {
                let remaining = options
                    .background_wait_timeout
                    .saturating_sub(done_at.elapsed());
                if remaining.is_zero() {
                    Duration::from_millis(50)
                } else {
                    remaining
                }
            } else {
                Duration::from_secs(3600)
            };
            // The branch is disabled once acknowledged; the far-future sleep is built but never polled
            let ack_deadline = match prompt_ack.as_ref() {
                Some(watch) => tokio::time::Instant::from_std(watch.hard_deadline(&ack_deadlines)),
                None => tokio::time::Instant::now() + Duration::from_secs(3600),
            };

            tokio::select! {
                biased;
                msg = acp_rx.recv() => {
                    let Some(msg) = msg else {
                        emitter.on_error("Connection closed unexpectedly", None);
                        connection_closed = true;
                        break;
                    };
                    let msg = msg.boxed();
                    if let Some(watch) = prompt_ack.as_ref()
                        && headless_ack_signal(&msg, &session_id, watch.prompt_id()).is_some()
                    {
                        prompt_ack = None;
                    }
                    handle_headless_acp_message(
                        msg,
                        &mut emitter,
                        t_prompt,
                        &mut ttf_logged,
                        options.yolo,
                        &mut pending_bg,
                        &mut background_lifecycle,
                    );
                }
                res = &mut prompt_fut, if prompt_result.is_none() => {
                    prompt_ack = None;
                    prompt_result = Some(res);
                    prompt_done_at = Some(Instant::now());
                    if !options.wait_for_background {
                        drain_acp_with_grace(
                            &mut acp_rx,
                            Duration::from_millis(750),
                            &mut emitter,
                            t_prompt,
                            &mut ttf_logged,
                            options.yolo,
                            &mut pending_bg,
                            &mut background_lifecycle,
                        )
                        .await;
                        break;
                    }
                    // Drain now so a task_backgrounded around completion is recorded before the empty-check.
                    drain_pending_acp_messages(
                        &mut acp_rx,
                        &mut emitter,
                        t_prompt,
                        &mut ttf_logged,
                        options.yolo,
                        &mut pending_bg,
                        &mut background_lifecycle,
                    );
                }
                _ = tokio::time::sleep(timeout_deadline), if options.wait_for_background
                    && prompt_result.is_some()
                    && !pending_bg.is_empty() =>
                {
                    // Wake to re-check the timeout at the top of the loop.
                }
                _ = tokio::time::sleep_until(ack_deadline), if prompt_ack.is_some() => {
                    let Some(watch) = prompt_ack.take() else {
                        unreachable!("branch precondition is `prompt_ack.is_some()`")
                    };
                    let err = abort_unacknowledged_prompt(
                        &acp_tx,
                        &session_id,
                        watch.prompt_id(),
                        watch.waited(Instant::now()),
                        &ack_deadlines,
                    )
                    .await;
                    prompt_result = Some(Err(err));
                    prompt_unacknowledged = true;
                    break;
                }
            }
        }

        // Final drain-to-empty so the reaper sees work buffered right at exit (the timeout path skips draining).
        drain_pending_acp_messages(
            &mut acp_rx,
            &mut emitter,
            t_prompt,
            &mut ttf_logged,
            options.yolo,
            &mut pending_bg,
            &mut background_lifecycle,
        );

        if !pending_bg.is_empty() {
            tracing::warn!(
                pending_bg = pending_bg.len(),
                "headless: killing background work still pending at exit"
            );
            reap_pending_background_tasks(&pending_bg, &session_id, &acp_tx).await;
        }
    }

    if prompt_unacknowledged {
        // A shell that never took the prompt may never answer the log notification either; the fail-safe lines were written directly
        if tokio::time::timeout(
            prompt_ack::HEADLESS_ABORT_SEND_TIMEOUT,
            crate::unified_log::flush_blocking(),
        )
        .await
        .is_err()
        {
            tracing::warn!(
                "headless: unified log flush timed out behind the unacknowledged prompt"
            );
        }
    } else {
        crate::unified_log::flush_blocking().await;
    }

    if track_active {
        // Non-blocking flock so a slow/network ~/.grok can't hang exit.
        let _ = distill_active_sessions::try_unregister(&session_id);
    }
    let outcome: Result<()> = match prompt_result {
        // Mid-turn close skips the partial result; the shared drain below still runs.
        _ if connection_closed => Err(anyhow::anyhow!("Connection closed unexpectedly")),
        Some(Ok(resp)) => {
            let stop_reason = stop_reason_wire(resp.stop_reason);
            emitter.set_structured_output_from_meta(resp.meta.as_ref());
            emitter.set_usage_from_meta(resp.meta.as_ref());
            // Prefer the response `_meta` ids, falling back to the typed session id rather than "".
            let sid = resp
                .meta
                .as_ref()
                .and_then(|m| m.get("sessionId"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| session_id.0.as_ref());
            let rid = match resp
                .meta
                .as_ref()
                .and_then(|m| m.get("requestId"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(r) => r,
                None => {
                    tracing::warn!(
                        "headless: prompt response carried no requestId; emitting an empty requestId"
                    );
                    ""
                }
            };
            let is_max_turns = resp
                .meta
                .as_ref()
                .and_then(|m| m.get(crate::app::CANCELLATION_CATEGORY_KEY))
                .and_then(|v| v.as_str())
                == Some(distill_shell::session::commands::MAX_TURNS_REACHED_CATEGORY);
            if is_max_turns {
                emitter.on_max_turns();
                emitter.on_end(&stop_reason, sid, rid);
                Err(HeadlessExit {
                    code: 3,
                    message: "max turns reached".to_string(),
                }
                .into())
            } else {
                emitter.on_end(&stop_reason, sid, rid);
                Ok(())
            }
        }
        Some(Err(err)) => {
            let msg = if i32::from(err.code) == RATE_LIMITED_ERROR_CODE {
                let detail = err.data.as_ref().and_then(error_detail_from_data);
                crate::app::sanitize_user_error(&format_rate_limited_user_message(
                    detail.as_deref(),
                    is_api_key_auth,
                ))
            } else {
                err.to_string()
            };
            if let Some(usage) = distill_shell::sampling::error::prompt_usage_from_error(&err) {
                match serde_json::to_value(&usage) {
                    Ok(v) => emitter.usage = Some(v),
                    // Log rather than swallow: a serialize failure would drop the frozen spend fields.
                    Err(e) => tracing::warn!(
                        error = %e,
                        "headless: failed to serialize prompt-error usage; spend fields dropped"
                    ),
                }
            }
            let stop_reason_override =
                (distill_shell::sampling::error::stop_reason_for_turn_error(&err) == "MaxTokens")
                    .then_some("max_tokens");
            emitter.on_error(&msg, stop_reason_override);
            Err(HeadlessExit {
                code: exit_code_for_turn_error(&err),
                message: msg,
            }
            .into())
        }
        None => Ok(()),
    };

    let flush_error = if options.memory_flush && outcome.is_ok() {
        run_headless_memory_flush(
            &acp_tx,
            &mut acp_rx,
            &session_id,
            &mut emitter,
            options.yolo,
        )
        .await
        .err()
    } else {
        None
    };

    distill_shell::upload::drain_pending_uploads_at_exit().await;

    if let Some(err) = emitter.take_output_error() {
        return Err(anyhow::Error::new(err).context("headless: stdout write failed"));
    }
    if let Some(e) = flush_error {
        return Err(e);
    }
    outcome
}

/// Invoke `x.ai/memory/flush` and wait for the flush LLM to finish.
async fn run_headless_memory_flush(
    acp_tx: &AcpAgentTx,
    acp_rx: &mut AcpClientRx,
    session_id: &acp::SessionId,
    emitter: &mut HeadlessEmitter,
    yolo: bool,
) -> Result<()> {
    let params = serde_json::json!({ "session_id": session_id.0.to_string() });
    let raw = serde_json::value::to_raw_value(&params)
        .map_err(|e| anyhow::anyhow!("serialize memory flush params: {e}"))?;
    let request = acp::ExtRequest::new("x.ai/memory/flush", raw.into());
    let mut flush_fut = Box::pin(acp_send(request, acp_tx));
    let t0 = Instant::now();
    let mut ttf_logged = true;
    let mut pending_bg = HashSet::new();
    let mut background_lifecycle = BackgroundLifecycleState::default();
    let response = loop {
        tokio::select! {
            biased;
            msg = acp_rx.recv() => {
                let Some(msg) = msg else {
                    anyhow::bail!("connection closed while waiting for memory flush");
                };
                handle_headless_acp_message(
                    msg.boxed(),
                    emitter,
                    t0,
                    &mut ttf_logged,
                    yolo,
                    &mut pending_bg,
                    &mut background_lifecycle,
                );
            }
            res = &mut flush_fut => break res,
        }
    };
    drain_pending_acp_messages(
        acp_rx,
        emitter,
        t0,
        &mut ttf_logged,
        yolo,
        &mut pending_bg,
        &mut background_lifecycle,
    );
    let response = response.map_err(|e| anyhow::anyhow!("memory flush failed: {e}"))?;
    let response = serde_json::from_str::<MemoryFlushResponse>(response.0.get())
        .map_err(|e| anyhow::anyhow!("memory flush returned an unreadable response: {e}"))?;
    if !response.flushed {
        anyhow::bail!("memory flush skipped: {}", response.summary());
    }
    Ok(())
}

/// Background work tracked for exit: bash/monitor tasks and background subagents, keyed by id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BackgroundWork {
    Task(String),
    Subagent(String),
}

#[derive(Default)]
struct BackgroundLifecycleState {
    completed_tasks: HashSet<String>,
    subagents: HashMap<String, SubagentLifecycleState>,
}

/// Ext request that kills one unit of background work (subagent cancel or task kill).
fn reap_request_for_work(
    work: &BackgroundWork,
    session_id: &acp::SessionId,
) -> serde_json::Result<acp::ExtRequest> {
    let (method, params) = match work {
        BackgroundWork::Subagent(id) => (
            "x.ai/subagent/cancel",
            serde_json::value::to_raw_value(&CancelSubagentRequest {
                subagent_id: id.clone(),
            })?,
        ),
        BackgroundWork::Task(id) => (
            "x.ai/task/kill",
            serde_json::value::to_raw_value(&KillTaskRequest {
                session_id: session_id.0.to_string(),
                task_id: id.clone(),
                source: distill_shell::extensions::task::TaskKillSource::Teardown,
            })?,
        ),
    };
    Ok(acp::ExtRequest::new(method, params.into()))
}

/// Best-effort kill of background work still pending at exit so it never outlives the process.
async fn reap_pending_background_tasks(
    pending_bg: &HashSet<BackgroundWork>,
    session_id: &acp::SessionId,
    acp_tx: &AcpAgentTx,
) {
    for work in pending_bg {
        let request = match reap_request_for_work(work, session_id) {
            Ok(request) => request,
            Err(e) => {
                tracing::warn!(?work, error = %e, "headless: failed to build reap request");
                continue;
            }
        };
        let method = request.method.clone();
        match tokio::time::timeout(Duration::from_secs(10), acp_send(request, acp_tx)).await {
            Ok(Ok(_)) => {
                tracing::debug!(?work, %method, "headless: reaped pending background work")
            }
            Ok(Err(e)) => {
                tracing::warn!(?work, %method, error = %e, "headless: failed to reap background work")
            }
            Err(_) => {
                tracing::warn!(?work, %method, "headless: timed out reaping background work")
            }
        }
    }
}

fn track_background_lifecycle(
    event: ExtEvent,
    pending_bg: &mut HashSet<BackgroundWork>,
    state: &mut BackgroundLifecycleState,
) {
    match event {
        ExtEvent::TaskBackgrounded {
            task_id,
            is_monitor,
        } => {
            if state.completed_tasks.contains(&task_id) {
                tracing::debug!(
                    is_monitor,
                    "headless: ignoring task_backgrounded for already-completed task"
                );
            } else {
                pending_bg.insert(BackgroundWork::Task(task_id));
            }
        }
        ExtEvent::TaskCompleted { task_id } => {
            pending_bg.remove(&BackgroundWork::Task(task_id.clone()));
            state.completed_tasks.insert(task_id);
        }
        ExtEvent::SubagentSpawned {
            subagent_id,
            attempt_id,
            event_seq,
        } => {
            let lifecycle = state.subagents.entry(subagent_id.clone()).or_default();
            if let SubagentLifecycleReduction::Accepted(accepted) = lifecycle.reduce(
                SubagentLifecycleTransition::Spawned,
                attempt_id.as_deref(),
                event_seq,
            ) {
                let effect = accepted.effect();
                accepted.commit(lifecycle);
                match effect {
                    SubagentLifecycleEffect::Apply | SubagentLifecycleEffect::ApplyNewAttempt => {
                        pending_bg.insert(BackgroundWork::Subagent(subagent_id));
                    }
                    SubagentLifecycleEffect::ApplyWithPendingFinish => {
                        pending_bg.remove(&BackgroundWork::Subagent(subagent_id));
                    }
                    SubagentLifecycleEffect::AwaitSpawn | SubagentLifecycleEffect::RecordOnly => {}
                }
            }
        }
        ExtEvent::SubagentProgress {
            subagent_id,
            attempt_id,
            event_seq,
        } => {
            if let Some(lifecycle) = state.subagents.get_mut(&subagent_id)
                && let SubagentLifecycleReduction::Accepted(accepted) = lifecycle.reduce(
                    SubagentLifecycleTransition::Progress,
                    attempt_id.as_deref(),
                    event_seq,
                )
            {
                accepted.commit(lifecycle);
            }
        }
        ExtEvent::SubagentFinished {
            subagent_id,
            attempt_id,
            event_seq,
        } => {
            let lifecycle = state.subagents.entry(subagent_id.clone()).or_default();
            if let SubagentLifecycleReduction::Accepted(accepted) = lifecycle.reduce(
                SubagentLifecycleTransition::Finished,
                attempt_id.as_deref(),
                event_seq,
            ) {
                let effect = accepted.effect();
                accepted.commit(lifecycle);
                if effect == SubagentLifecycleEffect::Apply {
                    pending_bg.remove(&BackgroundWork::Subagent(subagent_id));
                }
            }
        }
        ExtEvent::MonitorEvent | ExtEvent::None | ExtEvent::Lifecycle(_) | ExtEvent::Stream(_) => {}
    }
}

/// Non-blocking drain-to-empty of `acp_rx`.
/// Background work buffered around prompt completion is recorded in `pending_bg` before the empty-check decides whether to exit.
#[allow(clippy::too_many_arguments)]
fn drain_pending_acp_messages(
    acp_rx: &mut AcpClientRx,
    emitter: &mut HeadlessEmitter,
    t_prompt: Instant,
    ttf_logged: &mut bool,
    yolo: bool,
    pending_bg: &mut HashSet<BackgroundWork>,
    background_lifecycle: &mut BackgroundLifecycleState,
) {
    while let Ok(msg) = acp_rx.try_recv() {
        handle_headless_acp_message(
            msg.boxed(),
            emitter,
            t_prompt,
            ttf_logged,
            yolo,
            pending_bg,
            background_lifecycle,
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn drain_acp_with_grace(
    acp_rx: &mut AcpClientRx,
    grace: Duration,
    emitter: &mut HeadlessEmitter,
    t_prompt: Instant,
    ttf_logged: &mut bool,
    yolo: bool,
    pending_bg: &mut HashSet<BackgroundWork>,
    background_lifecycle: &mut BackgroundLifecycleState,
) {
    let deadline = Instant::now() + grace;
    loop {
        while let Ok(msg) = acp_rx.try_recv() {
            handle_headless_acp_message(
                msg.boxed(),
                emitter,
                t_prompt,
                ttf_logged,
                yolo,
                pending_bg,
                background_lifecycle,
            );
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        tokio::select! {
            biased;
            msg = acp_rx.recv() => {
                let Some(msg) = msg else { break; };
                handle_headless_acp_message(
                    msg.boxed(),
                    emitter,
                    t_prompt,
                    ttf_logged,
                    yolo,
                    pending_bg,
                    background_lifecycle,
                );
            }
            _ = tokio::time::sleep(remaining) => {
                break;
            }
        }
    }
}

/// Process one inbound ACP client message; shared by `recv()` and `try_recv()`.
#[allow(clippy::too_many_arguments)]
fn handle_headless_acp_message(
    msg: AcpClientMessageBox,
    emitter: &mut HeadlessEmitter,
    t_prompt: Instant,
    ttf_logged: &mut bool,
    yolo: bool,
    pending_bg: &mut HashSet<BackgroundWork>,
    background_lifecycle: &mut BackgroundLifecycleState,
) {
    match msg {
        AcpClientMessageBox::SessionNotification(boxed) => {
            match &boxed.request.update {
                acp::SessionUpdate::AgentMessageChunk(chunk) => {
                    if let acp::ContentBlock::Text(text) = &chunk.content
                        && !text.text.is_empty()
                    {
                        if !*ttf_logged {
                            *ttf_logged = true;
                            tracing::debug!(
                                elapsed_ms = t_prompt.elapsed().as_millis() as u64,
                                "headless: time-to-first-chunk"
                            );
                        }
                        emitter.on_text_chunk(&text.text);
                    }
                }
                acp::SessionUpdate::AgentThoughtChunk(chunk) => {
                    if let acp::ContentBlock::Text(text) = &chunk.content
                        && !text.text.is_empty()
                    {
                        if !*ttf_logged {
                            *ttf_logged = true;
                            tracing::debug!(
                                elapsed_ms = t_prompt.elapsed().as_millis() as u64,
                                "headless: time-to-first-thought"
                            );
                        }
                        emitter.on_thought_chunk(&text.text);
                    }
                }
                acp::SessionUpdate::ToolCall(_)
                | acp::SessionUpdate::ToolCallUpdate(_)
                | acp::SessionUpdate::Plan(_)
                | acp::SessionUpdate::AvailableCommandsUpdate(_) => {
                    if let Some(event) = map_session_update(&boxed.request.update) {
                        emitter.reduce_and_emit(event);
                    }
                }
                _ => {}
            }
            let _ = boxed.response_tx.send(Ok(()));
        }
        AcpClientMessageBox::RequestPermission(req) => {
            if yolo {
                if let Some(resp) = auto_respond_to_permissions(
                    &req.request,
                    &[
                        acp::PermissionOptionKind::AllowOnce,
                        acp::PermissionOptionKind::AllowAlways,
                    ],
                ) {
                    let _ = req.response_tx.send(Ok(resp));
                } else {
                    let _ = req.response_tx.send(Ok(acp::RequestPermissionResponse::new(
                        acp::RequestPermissionOutcome::Cancelled,
                    )));
                }
            } else {
                let _ = req.response_tx.send(Ok(acp::RequestPermissionResponse::new(
                    acp::RequestPermissionOutcome::Cancelled,
                )));
            }
        }
        AcpClientMessageBox::ExtNotification(notif) => {
            let event = handle_ext_notification(&notif);
            let _ = notif.response_tx.send(Ok(()));
            match event {
                ExtEvent::Lifecycle(l) => emitter.on_lifecycle(l),
                ExtEvent::Stream(event) => emitter.reduce_and_emit(*event),
                other => track_background_lifecycle(other, pending_bg, background_lifecycle),
            }
        }
        AcpClientMessageBox::WaitForTerminalExit(args) => {
            args.response_tx
                .send(Err(crate::acp::wait_for_exit_not_supported(
                    "headless mode",
                )))
                .ok();
        }
        AcpClientMessageBox::ExtMethod(args) => reply_headless_ext_method(args),
        _ => {}
    }
}

#[cfg(test)]
#[path = "headless/background_lifecycle_tests.rs"]
mod background_lifecycle_tests;

#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;
