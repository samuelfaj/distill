// Modified for Distill by Samuel Fajreldines, 2026.
//! ACP [session setup]: the four methods that create, attach to, and free a session.
//! Split from `acp_agent.rs`, whose trait impl delegates all four.
//!
//! [session setup]: https://agentclientprotocol.com/protocol/v1/session-setup
use super::reasoning_effort::{
    NewSessionEffort, SessionMainMeta, resolve_new_session_effort_hint, split_new_session_effort,
};
use super::sampler_prewarm::spawn_sampler_transport_prewarm;
use super::*;
use crate::agent::session_metrics::SessionStartKind;
use crate::sampling::EffortTarget;
/// Refusals resume must give verbatim, so a test cannot mistake some other `invalid_params` for the guard it is pinning.
pub(super) const RESUME_REFUSES_CHAT: &str =
    "session/resume is not supported for chat sessions; use session/load";
pub(super) const RESUME_REFUSES_EXTRA_DIRS: &str =
    "session/resume does not support additionalDirectories";
const TOOL_OVERRIDES_ECHO_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
const BACKGROUND_TASKS_SNAPSHOT_ACK_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
async fn read_applied_tool_overrides(
    cmd_tx: &tokio::sync::mpsc::UnboundedSender<SessionCommand>,
) -> Option<distill_sampling_types::ToolOverrides> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    if cmd_tx
        .send(SessionCommand::GetToolOverrides { respond_to: tx })
        .is_err()
    {
        tracing::warn!("tool-overrides echo: session actor command channel closed");
        return None;
    }
    match tokio::time::timeout(TOOL_OVERRIDES_ECHO_BUDGET, rx).await {
        Ok(Ok(overrides)) => overrides,
        Ok(Err(_)) => {
            tracing::warn!("tool-overrides echo: session actor dropped the response channel");
            None
        }
        Err(_) => {
            tracing::warn!("tool-overrides echo exceeded its budget; continuing without echo");
            None
        }
    }
}
/// The default-model `session/new` echo: the signature admits only spawn-time data, never an actor channel, so this reply path cannot wait on session startup.
fn spawn_snapshot_tool_overrides(
    snapshot: &crate::session::SpawnSnapshot,
) -> Option<distill_sampling_types::ToolOverrides> {
    snapshot.applied_tool_overrides.clone()
}
fn insert_applied_tool_overrides(
    meta: &mut serde_json::Map<String, serde_json::Value>,
    echo: Option<&distill_sampling_types::ToolOverrides>,
) {
    if let Some(overrides) = echo {
        meta.insert(
            "toolOverrides".to_string(),
            serde_json::to_value(overrides).expect("ToolOverrides is always serializable"),
        );
    }
}
/// Parse the client-claimed `_meta.sessionKind` on `session/new`.
/// `headless` is the only client-minted kind; the `subagent*` namespace is server-owned.
/// Other values stay forward-compatible and leave the session unstamped.
fn parse_client_session_kind(meta: Option<&acp::Meta>) -> Result<Option<String>, acp::Error> {
    let Some(kind) = meta
        .and_then(|m| m.get("sessionKind").or_else(|| m.get("session_kind")))
        .and_then(|v| v.as_str())
    else {
        return Ok(None);
    };
    if kind == "headless" {
        return Ok(Some(kind.to_owned()));
    }
    if kind.starts_with("subagent") {
        return Err(acp::Error::invalid_params()
            .data("_meta.sessionKind uses the server-reserved subagent namespace"));
    }
    tracing::warn!(kind, "ignoring unsupported _meta.sessionKind claim");
    Ok(None)
}
/// Per-client capabilities for one session.
/// Leader mode injects these per request, so they belong to the request rather than to the agent.
struct ClientCaps {
    code_nav: bool,
    terminal: bool,
    fs_read: bool,
    fs_write: bool,
}
/// What an attach recovers from disk before the plan mode moves into the actor.
/// It holds telemetry counters and the parked approval the rebuilt actor has to re-ask.
struct RestoredSignals {
    compaction_count: u64,
    turn_count: u64,
    tool_call_count: u64,
    plan_mode_state: distill_telemetry::events::PlanModeState,
    /// A parked `exit_plan_mode` approval must be re-issued once a client is back.
    awaiting_plan_approval: bool,
}
impl RestoredSignals {
    fn read(
        signals: Option<&crate::session::signals::SessionSignals>,
        plan_mode: Option<&crate::session::plan_mode::PlanModeSnapshot>,
    ) -> Self {
        use crate::session::plan_mode::PlanModeState;
        use distill_telemetry::events::PlanModeState as Reported;
        Self {
            compaction_count: signals.map(|s| s.compaction_count as u64).unwrap_or(0),
            turn_count: signals.map(|s| s.turn_count as u64).unwrap_or(0),
            tool_call_count: signals.map(|s| s.tool_call_count as u64).unwrap_or(0),
            plan_mode_state: match plan_mode.map(|s| s.state) {
                Some(PlanModeState::Pending) => Reported::Pending,
                Some(PlanModeState::Active | PlanModeState::ExitPending) => Reported::Active,
                Some(PlanModeState::Inactive) | None => Reported::Inactive,
            },
            awaiting_plan_approval: plan_mode.is_some_and(|s| s.awaiting_plan_approval),
        }
    }
}
/// Which ACP method is attaching to an existing session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttachOperation {
    Load,
    Resume,
}
impl AttachOperation {
    pub(super) fn start_kind(self) -> SessionStartKind {
        match self {
            Self::Load => SessionStartKind::Load,
            Self::Resume => SessionStartKind::Resume,
        }
    }
}
/// What the two attach methods do differently, decided in one exhaustive match so a branch further down cannot quietly skip [`AttachOperation`].
/// It is not carried in the request's `_meta`, where resume used to write it: that lets a client spoof it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AttachPolicy {
    /// Skip the transcript replay before responding.
    pub(super) no_replay: bool,
    /// Check the session's persisted HEAD out into the caller's `cwd`.
    pub(super) restore_code: bool,
}
impl AttachPolicy {
    pub(super) fn resolve(
        op: AttachOperation,
        meta: Option<&acp::Meta>,
        agent_restore_code: bool,
    ) -> Self {
        let explicit_restore_code = meta
            .and_then(|m| m.get("x.ai/restore_code"))
            .and_then(|v| v.as_bool());
        match op {
            AttachOperation::Load => Self {
                no_replay: parse_no_replay(meta),
                restore_code: explicit_restore_code.unwrap_or(agent_restore_code),
            },
            AttachOperation::Resume => Self {
                no_replay: true,
                restore_code: false,
            },
        }
    }
}
/// Client-supplied routing an attach's replay must echo: the `x.ai/persist` blob, the leader unicast target, and the reconnect cursor.
/// All ride the load request's `_meta`.
struct ReplayRouting<'a> {
    persist_data: Option<&'a serde_json::Value>,
    target_client_id: Option<&'a serde_json::Value>,
    cursor: Option<&'a str>,
}
/// The workspace a session runs in, with its MCP servers already merged.
pub(super) struct SessionWorkspace {
    cwd: AbsPathBuf,
    remote_settings: Option<crate::util::config::RemoteSettings>,
    initial_client_mcp_servers: Vec<acp::McpServer>,
    pub(super) mcp_servers: Vec<acp::McpServer>,
    mcp_meta_config_map: McpMetaConfigMap,
    trust_scan: crate::agent::folder_trust::TrustScan,
}
fn session_info_for(session_id: &acp::SessionId, cwd: &AbsPathBuf) -> SessionInfo {
    SessionInfo {
        id: session_id.clone(),
        cwd: cwd.as_str().to_owned(),
    }
}
/// The liveness bump runs on every call, before the sweep and before this session is loaded:
/// another process's sweep may be judging the dir right now, and it only sees mtimes.
fn spawn_session_sweep(session_info: &SessionInfo) {
    use crate::session::persistence;
    let live_session_dir = persistence::session_dir(session_info);
    persistence::mark_session_live(&live_session_dir);
    tokio::task::spawn_blocking(move || {
        persistence::cleanup_stale_sessions(&live_session_dir);
    });
    tokio::spawn(async {
        // Not while the conversation opens, and not in a `distill -p` that is over in seconds
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        tokio::task::spawn_blocking(crate::jev_store::remove_unreachable_outputs);
    });
}
fn log_session_started(
    session_id: &acp::SessionId,
    kind: SessionStartKind,
    setup_duration: std::time::Duration,
    restored_from_disk: bool,
) {
    distill_telemetry::session_ctx::log_session_event(
        crate::agent::session_metrics::SessionStarted::new(
            session_id.0.to_string(),
            kind,
            setup_duration,
            restored_from_disk,
        ),
    );
}
impl MvpAgent {
    /// Read this client's capabilities, falling back to the agent's own state where the request says nothing.
    fn resolve_client_caps(
        &self,
        meta: Option<&acp::Meta>,
        init: &acp::InitializeRequest,
    ) -> ClientCaps {
        let (terminal, fs_read, fs_write) = Self::resolve_client_io_caps(meta, init);
        ClientCaps {
            code_nav: meta
                .and_then(|m| m.get("codeNavEnabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| self.code_nav_enabled.get()),
            terminal,
            fs_read,
            fs_write,
        }
    }
    /// Resolve the workspace both pipelines run in.
    /// Folder trust is recorded before the MCP merge so an untrusted workspace's repo-local servers are dropped before anything spawns against them.
    pub(super) async fn resolve_workspace(
        &self,
        cwd: &std::path::Path,
        client_mcp_servers: Vec<acp::McpServer>,
        meta: Option<&acp::Meta>,
    ) -> Result<SessionWorkspace, acp::Error> {
        let cwd = AbsPathBuf::new(cwd.to_path_buf())
            .map_err(|e| acp::Error::invalid_params().data(e.to_string()))?;
        let remote_settings = self.cfg.borrow().remote_settings.clone();
        self.report_setup_phase(SessionSetupPhase::FolderTrust);
        let (_allowed, trust_scan) =
            folder_trust::gather_and_record(cwd.as_path(), remote_settings.as_ref(), false);
        let no_tools = self.cfg.borrow().cli_agent_overrides.allows_no_tools();
        let (initial_client_mcp_servers, mcp_servers) = if no_tools {
            // Nothing in this session could call them
            (Vec::new(), Vec::new())
        } else {
            self.resolve_mcp_servers(client_mcp_servers, cwd.as_path())
                .await
        };
        Ok(SessionWorkspace {
            cwd,
            remote_settings,
            initial_client_mcp_servers,
            mcp_servers,
            mcp_meta_config_map: parse_mcp_meta_config(meta),
            trust_scan,
        })
    }
    /// Start the relay mirror for a session and forward its connection state to the client.
    /// Returns `None` when relay is not configured.
    fn start_relay_sync(
        &self,
        session_id: &acp::SessionId,
        session_info: &crate::session::info::Info,
    ) -> Option<crate::relay::RelaySync> {
        let sync = self.create_relay_sync(&session_id.0, session_info)?;
        Self::spawn_relay_state_forwarder(
            sync.subscribe_state(),
            sync.session_id().to_owned(),
            self.gateway.clone(),
        );
        Some(sync)
    }
    /// Where generated titles are pushed, suppressed for ZDR teams.
    fn registry_title_sync(
        &self,
    ) -> Option<crate::session::persistence::RegistryGeneratedTitleSync> {
        self.session_registry_client().map(|client| {
            crate::session::persistence::RegistryGeneratedTitleSync {
                client,
                suppress_for_zdr: self
                    .auth_manager
                    .current_or_expired()
                    .is_some_and(|a| a.is_zdr_team()),
            }
        })
    }
}
/// A blocking step in `new_session_inner`, recorded on entry so a timeout can name the stuck step.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr, strum::EnumMessage, strum::EnumString,
)]
#[strum(serialize_all = "snake_case")]
pub enum SessionSetupPhase {
    #[strum(message = "signing you in")]
    Auth,
    #[strum(message = "preparing your workspace")]
    ResolveWorkspace,
    #[strum(message = "checking whether this folder is trusted")]
    FolderTrust,
    #[strum(message = "loading your plugins")]
    PluginRegistry,
    #[strum(message = "setting up your tools")]
    McpMerge,
    #[cfg(all(feature = "local-workspace", unix))]
    #[strum(message = "starting your workspace")]
    LocalWorkspace,
    #[strum(message = "opening your history")]
    PersistenceInit,
    #[strum(message = "starting the agent")]
    SpawnSessionActor,
    #[cfg(feature = "local-workspace")]
    #[strum(message = "waiting for your workspace")]
    WorkspaceHandshake,
    #[strum(message = "switching to your model")]
    ModelSwitch,
    #[strum(message = "switching you to an available model")]
    ModelNotAllowed,
    #[strum(message = "scanning your repository")]
    GitDiscovery,
    #[strum(message = "finishing up")]
    FinalizeResponse,
    #[strum(message = "applying your tool settings")]
    ToolOverrides,
    #[strum(message = "getting your session ready")]
    ResponseReady,
}
/// Wire method for the setup-progress notification, mirroring `x.ai/mcp/init_progress`.
const SESSION_SETUP_METHOD: &str = "x.ai/session/setup";
/// Context for the session op currently reporting setup phases.
struct SessionSetupContext {
    /// Wire label for the payload's `method`; `session/new` today.
    method: &'static str,
    /// Best-known session id for routing: `_meta.sessionId`, then the minted id.
    session_id: Option<String>,
}
tokio::task_local! {
    /// Present only while `new_session_inner` runs, so `report_setup_phase` stays silent on the
    /// load/resume paths. Task-local, not thread-local: each request is its own `spawn_local` task.
    static SESSION_SETUP_CONTEXT: std::cell::RefCell<SessionSetupContext>;
}
impl MvpAgent {
    /// Log a `new_session_inner` step and push it to the client; a no-op off the `session/new` path.
    pub(super) fn report_setup_phase(&self, phase: SessionSetupPhase) {
        let Ok((method, session_id)) = SESSION_SETUP_CONTEXT.try_with(|ctx| {
            let ctx = ctx.borrow();
            (ctx.method, ctx.session_id.clone())
        }) else {
            return;
        };
        let name = <&'static str>::from(&phase);
        let ctx = serde_json::json!({
            "method": method,
            "phase": name,
            "sessionId": session_id.as_deref(),
        });
        if let Ok(params) = serde_json::value::to_raw_value(&ctx) {
            let _ = self
                .gateway
                .forward_fire_and_forget(acp::ExtNotification::new(
                    SESSION_SETUP_METHOD,
                    params.into(),
                ));
        }
        distill_telemetry::unified_log::info(
            "session.setup.phase",
            session_id.as_deref(),
            Some(ctx),
        );
    }
    /// Scopes `SESSION_SETUP_CONTEXT` to this create so only `session/new` reports phases.
    pub(super) async fn new_session_inner(
        &self,
        arguments: acp::NewSessionRequest,
    ) -> Result<acp::NewSessionResponse, acp::Error> {
        let client_session_id = arguments
            .meta
            .as_ref()
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        SESSION_SETUP_CONTEXT
            .scope(
                std::cell::RefCell::new(SessionSetupContext {
                    method: "session/new",
                    session_id: client_session_id,
                }),
                self.new_session_inner_impl(arguments),
            )
            .await
    }
    async fn new_session_inner_impl(
        &self,
        arguments: acp::NewSessionRequest,
    ) -> Result<acp::NewSessionResponse, acp::Error> {
        let _release = crate::heap_profile::ReleaseWhenIdle;
        let session_started_at = std::time::Instant::now();
        reject_chat_kind_without_feature(arguments.meta.as_ref())?;
        let worker_override = crate::session::handle::new_session_worker_state();
        crate::extensions::session_worker_model::apply_meta_or_snapshot(
            &worker_override,
            crate::extensions::session_worker_model::worker_from_meta(arguments.meta.as_ref())?,
            crate::extensions::session_worker_model::config_worker_snapshot(),
        );
        tracing::debug!(config = ?self.sampling_config, "Received new session request {arguments:?}");
        let init = self.initialize_request.get().ok_or_else(|| {
            acp::Error::invalid_params().data("initialize must be called before new_session")
        })?;
        self.report_setup_phase(SessionSetupPhase::Auth);
        self.seed_client_config_auth_if_available();
        self.spawn_settings_reapply();
        self.report_setup_phase(SessionSetupPhase::ResolveWorkspace);
        let SessionWorkspace {
            cwd,
            remote_settings,
            initial_client_mcp_servers,
            mcp_servers,
            mcp_meta_config_map,
            trust_scan,
        } = self
            .resolve_workspace(
                &arguments.cwd,
                arguments.mcp_servers,
                arguments.meta.as_ref(),
            )
            .await?;
        let client_session_id = arguments
            .meta
            .as_ref()
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str());
        let client_session_kind = parse_client_session_kind(arguments.meta.as_ref())?;
        let is_headless = client_session_kind.as_deref() == Some("headless");
        let main_meta = SessionMainMeta::from_meta(arguments.meta.as_ref())
            .with_cli_model(self.cfg.borrow().default_model_override.as_deref());
        let custom_model_id = main_meta.model_id.as_deref();
        #[cfg(all(feature = "local-workspace", unix))]
        self.report_setup_phase(SessionSetupPhase::LocalWorkspace);
        #[cfg(all(feature = "local-workspace", unix))]
        let pending_local_workspace = self
            .start_own_local_workspace_if_needed(&mut session_meta_for_stamp, cwd.as_path())
            .await?;
        #[cfg(all(feature = "local-workspace", not(unix)))]
        {
            use crate::gateway_bridge::local_workspace_supervisor::LocalWorkspaceIntent;
            use crate::gateway_bridge::local_workspace_supervisor::SupervisorError;
            use crate::gateway_bridge::local_workspace_supervisor::parse_local_workspace_intent;
            if matches!(
                parse_local_workspace_intent(session_meta_for_stamp.as_ref()),
                Some(LocalWorkspaceIntent::Own { .. })
            ) {
                return Err(SupervisorError::UnsupportedPlatform.into_acp_error());
            }
        }
        #[allow(unused_variables)]
        let session_computer_sessions = resolve_session_computer_sessions(arguments.meta.as_ref())?;
        let is_chat_kind =
            ChatKindClaim::from_meta(arguments.meta.as_ref()).declared() == SessionKind::Chat;
        let session_yolo_mode = arguments
            .meta
            .as_ref()
            .and_then(|m| m.get("yoloMode"))
            .and_then(|v| v.as_bool())
            .unwrap_or(self.default_yolo_mode);
        let session_auto_mode = crate::session::auto_mode::resolve_session_auto_mode(
            arguments.meta.as_ref(),
            self.default_auto_mode,
            session_yolo_mode,
        );
        let session_id = match client_session_id {
            Some(s) => {
                uuid::Uuid::try_parse(s).map_err(|e| {
                    acp::Error::invalid_params().data(format!(
                        "Invalid UUID format for _meta.sessionId '{}': {}",
                        s, e
                    ))
                })?;
                acp::SessionId::new(s.to_string())
            }
            None => acp::SessionId::new(uuid::Uuid::now_v7().to_string()),
        };
        SESSION_SETUP_CONTEXT
            .with(|ctx| ctx.borrow_mut().session_id = Some(session_id.0.to_string()));
        reject_direct_hub_cloud_meta(arguments.meta.as_ref())?;
        let mut prefetch =
            crate::session::session_create_prefetch::SessionCreatePrefetch::launch_from_meta(
                cwd.as_path(),
                trust_scan,
                self.plugin_registry_handle.clone(),
                arguments.meta.as_ref(),
            );
        prefetch.resolve_trust(cwd.as_path(), remote_settings.as_ref());
        #[cfg(all(feature = "local-workspace", unix))]
        let mut local_ws_reap_guard =
            self.new_local_workspace_reap_guard(session_id.clone(), false);
        #[cfg(all(feature = "local-workspace", unix))]
        if let Some(handle) = pending_local_workspace {
            self.register_local_workspace_supervisor(session_id.clone(), handle);
            local_ws_reap_guard = self.new_local_workspace_reap_guard(session_id.clone(), true);
        }
        let mut session_timer = crate::instrumentation_timer!("session.new_session");
        session_timer.with_field("session_id", session_id.0.as_ref());
        session_timer.with_field("cwd", cwd.as_str());
        let client_identifier = arguments
            .meta
            .as_ref()
            .and_then(|m| m.get("clientIdentifier"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                self.initialize_request
                    .get()
                    .and_then(|req| req.meta.as_ref())
                    .and_then(|m| m.get("clientIdentifier"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            });
        let session_info = session_info_for(&session_id, &cwd);
        spawn_session_sweep(&session_info);
        // The account's current catalog decides whether a requested model is available.
        self.models_manager.subscription_models_settled().await;
        // Named accounts can supply the initial catalog even with no legacy login.
        if let Ok(routing) = crate::accounts::AccountStore::default().load_routing()
            && routing.enabled
            && routing.options.iter().any(|option| {
                let models = self.models_manager.models();
                config::find_model_by_id(&models, &option.main_model).is_none()
                    || config::find_model_by_id(&models, option.worker_model()).is_none()
                    || option
                        .worker_fallback_model
                        .as_deref()
                        .is_some_and(|id| config::find_model_by_id(&models, id).is_none())
            })
        {
            self.models_manager.refresh_chatgpt_models().await;
        }
        let mut model_agent_type: Option<String> = None;
        let mut session_sampling_override: Option<SamplingConfig> = None;
        let mut disallowed_custom: Option<String> = None;
        let requested_auto = custom_model_id == Some("auto");
        let session_initial_model =
            chat_initial_model(is_chat_kind, custom_model_id.filter(|_| !requested_auto));
        let build_custom_model_id = if is_chat_kind || requested_auto {
            None
        } else {
            custom_model_id
        };
        let campaign_nudge = if is_chat_kind {
            None
        } else {
            crate::util::config::campaign_driven_models_default().filter(|c| {
                build_custom_model_id.is_none()
                    || build_custom_model_id == c.pre_campaign.as_deref()
                    || build_custom_model_id == Some(c.value.as_str())
            })
        };
        let campaign_nudged = campaign_nudge.is_some();
        if let Some(c) = &campaign_nudge {
            tracing::info!(
                model = %c.value,
                requested = ?custom_model_id,
                "new_session: applying campaign-driven default model"
            );
        }
        let build_custom_model_id: Option<String> = campaign_nudge
            .map(|c| c.value)
            .or_else(|| build_custom_model_id.map(str::to_owned));
        let resolved_custom_model = build_custom_model_id
            .as_deref()
            .and_then(|custom_model| match self
                .resolve_model_id(&acp::ModelId::new(custom_model))
            {
                Ok(model) if model.info.user_selectable => {
                    model_agent_type = Some(model.info().agent_type.clone());
                    let origin_client = self
                        .origin_client_info_from_meta(arguments.meta.as_ref());
                    session_sampling_override = Some(
                        self.prepare_sampling_config_for_model(&model, origin_client),
                    );
                    Some(custom_model)
                }
                Ok(_) => {
                    tracing::warn!(
                        requested_model = custom_model,
                        "Requested model not allowed by the model allowlist; falling back to current default model"
                    );
                    if !campaign_nudged {
                        disallowed_custom = Some(custom_model.to_string());
                    }
                    None
                }
                Err(_) => {
                    tracing::warn!(
                        requested_model = custom_model,
                        fallback_model = %self.models_manager.current_model_id().0,
                        "Requested model not found, falling back to current default model"
                    );
                    None
                }
            });
        // The model of an account whose list did not load: another account must not answer in its place.
        if let Some(requested) = build_custom_model_id.as_deref()
            && resolved_custom_model.is_none()
            && disallowed_custom.is_none()
            && crate::agent::account_routing::names_auto_model(requested)
        {
            return Err(
                acp::Error::auth_required().data(format!("{requested} is not available right now"))
            );
        }
        if model_agent_type.is_none()
            && custom_model_id.is_none()
            && let Ok(default_model) =
                self.resolve_model_id(&self.models_manager.current_model_id())
        {
            model_agent_type = Some(default_model.info().agent_type.clone());
        } else if model_agent_type.is_none() && custom_model_id.is_some() {
            tracing::debug!(
                custom_model = ?custom_model_id,
                current_model_id = %self.models_manager.current_model_id().0,
                "Skipping current_model_id agent_type fallback: custom model was requested, \
                 avoiding cross-client agent_type contamination in leader mode"
            );
        }
        let origin_client = self.origin_client_info_from_meta(arguments.meta.as_ref());
        let mut session_sampling = session_sampling_override.unwrap_or_else(|| {
            self.resolve_sampling_config_for_model(
                &self.models_manager.current_model_id(),
                origin_client.clone(),
            )
        });
        let session_effort_auto = main_meta.effort_auto(self.models_manager.current_effort_auto());
        let effort_route = split_new_session_effort(
            resolved_custom_model,
            resolve_new_session_effort_hint(
                parse_reasoning_effort_meta(arguments.meta.as_ref()),
                self.models_manager.current_reasoning_effort(),
            ),
        );
        let spawn_effort = match effort_route {
            NewSessionEffort::Spawn(effort) => Some(effort),
            NewSessionEffort::Switch(_) | NewSessionEffort::None => None,
        };
        self.models_manager.apply_supported_effort(
            &mut session_sampling,
            spawn_effort.or_else(|| self.models_manager.current_reasoning_effort()),
            &session_id,
            EffortTarget::SummaryClient,
        );
        session_sampling.conversation_group_id = Some(
            crate::sampling::derive_conversation_group_id(session_id.0.as_ref()),
        );
        crate::extensions::session_worker_model::pin_from_meta(
            &mut session_sampling.extra_headers,
            arguments.meta.as_ref(),
            requested_auto,
        );
        session_sampling = if requested_auto {
            crate::agent::account_routing::explicit_auto_config(
                &session_sampling,
                &self.models_manager.models(),
            )
            .await
        } else {
            crate::agent::account_routing::select_startup_config(
                &session_sampling,
                &self.models_manager.models(),
                resolved_custom_model.is_some(),
            )
            .await
        }
        .map_err(|error| {
            crate::agent::account_routing::no_route_error(
                "No available account route for this session",
                &error,
            )
        })?;
        let account_route =
            crate::agent::account_routing::AccountRoute::read(&session_sampling.extra_headers)
                .ok()
                .flatten();
        // Auto chose this session's pair: its worker replaces the configured one.
        if let Some(route) = account_route
            .as_ref()
            .filter(|route| route.option_id.is_some() && !route.pinned)
        {
            session_sampling.extra_headers.shift_remove("x-distill-worker-pin");
            *worker_override.write() = Some(crate::session::handle::SessionWorker {
                model_id: Some(route.worker_model.clone()),
                effort: None,
            });
        }
        let account_main = account_route.map(|route| route.main_model);
        spawn_sampler_transport_prewarm(&session_sampling.base_url);
        let (summary_client, summary_model) = self.build_summary_client(&session_sampling)?;
        let title_utility_lane = self.build_title_utility_lane(&session_sampling, &summary_model);
        let relay_sync = self.start_relay_sync(&session_id, &session_info);
        let model_id = match &session_initial_model {
            Some(chat_model) => acp::ModelId::new(chat_model.clone()),
            None => resolved_custom_model
                .map(acp::ModelId::new)
                .unwrap_or_else(|| {
                    account_main
                        .as_deref()
                        .map(acp::ModelId::new)
                        .unwrap_or_else(|| self.models_manager.current_model_id())
                }),
        };
        let session_model_id = model_id.clone();
        self.report_setup_phase(SessionSetupPhase::PersistenceInit);
        let (persistence, root_identity) = if is_chat_kind {
            (crate::session::persistence::PersistenceHandle::noop(), None)
        } else {
            let _timer = crate::instrumentation_timer!("session.persistence_init");
            let registry_title_sync = self.registry_title_sync();
            crate::session::persistence::new(
                &session_info,
                model_id,
                crate::session::persistence::SessionDeps {
                    sampling_client: summary_client,
                    utility_lane: title_utility_lane,
                    storage_mode: self.storage_mode.get(),
                    auth_manager: Some(self.auth_manager.clone()),
                    relay_sync,
                    gateway: Some(self.gateway.clone()),
                    session_summary_model: summary_model,
                    registry_title_sync,
                    search_index: self.search_index_cell(),
                    session_kind: client_session_kind,
                },
            )
            .await
            .map(|(persistence, identity)| (persistence, Some(identity)))
            .map_err(|e| crate::session::persistence::io_error_to_acp(&e))?
        };
        self.set_turn_number(&session_id, 0u64);
        let chat_history = vec![];
        let ClientCaps {
            code_nav: client_code_nav_enabled,
            terminal: client_terminal,
            fs_read: client_fs_read,
            fs_write: client_fs_write,
        } = self.resolve_client_caps(arguments.meta.as_ref(), init);
        self.report_setup_phase(SessionSetupPhase::SpawnSessionActor);
        let spawn_res = {
            let mut timer = crate::instrumentation_timer!("session.spawn_session_actor");
            timer.with_field("session_id", session_id.0.as_ref());
            let mut spawn_opts = if is_chat_kind {
                SessionSpawnOptions {
                    worker_override,
                    ..chat_session_spawn_options(
                        session_info.clone(),
                        cwd.clone(),
                        arguments.meta.as_ref(),
                        model_agent_type.as_deref(),
                        session_model_id,
                        session_yolo_mode,
                    )
                }
            } else {
                SessionSpawnOptions {
                    session_info: session_info.clone(),
                    cwd: cwd.clone(),
                    mcp_servers,
                    initial_client_mcp_servers,
                    mcp_meta_config_map,
                    persistence,
                    root_identity: root_identity.and_then(|identity| {
                        super::agent_directory::PendingRootIdentity::parse(
                            identity,
                            crate::agent::roster::RosterOrigin::Local,
                        )
                    }),
                    attach_waiter: None,
                    chat_history,
                    rewind_points_file_path: None,
                    initial_total_tokens: 0,
                    origin_client: origin_client.clone(),
                    client_code_nav_enabled,
                    client_terminal,
                    client_fs_read,
                    client_fs_write,
                    envrc: None,
                    persisted_signals: None,
                    persisted_plan_mode: None,
                    persisted_goal_mode: None,
                    persisted_workflow_runs: Vec::new(),
                    persisted_announcement_state: None,
                    session_meta: arguments.meta.as_ref(),
                    prefetch: None,
                    model_agent_type: model_agent_type.as_deref(),
                    session_model_id,
                    initial_reasoning_effort: spawn_effort,
                    jev_effort_auto: Some(session_effort_auto),
                    worker_override,
                    session_yolo_mode,
                    session_auto_mode: session_auto_mode && !session_yolo_mode,
                    prompt_display_cwd: None,
                    is_headless,
                    is_chat_kind: false,
                }
            };
            spawn_opts.prefetch = Some(prefetch);
            let mut spawn_timer = crate::instrumentation_timer!("session.spawn");
            spawn_timer.with_field("session_id", session_id.0.as_ref());
            spawn_timer.with_subphase(distill_telemetry::startup::Subphase::SessionSpawn);
            let spawn_trace = distill_telemetry::startup::SpawnTraceContext::new(
                spawn_timer.subphase_span(),
                tracing::Span::current(),
            );
            self.spawn_and_register_session(init, spawn_opts, Some(spawn_trace))
                .await
        };
        #[cfg(all(feature = "local-workspace", unix))]
        if spawn_res.is_err() {
            self.shutdown_gateway_bridge(&session_id);
        }
        spawn_res?;
        tracing::debug!(session_id = %session_id.0, "new_session: spawn_session_actor");
        if session_computer_sessions
            .as_ref()
            .is_some_and(|sessions| !sessions.is_empty())
            && let Some(handle) = self.resident_handle(&session_id)
        {
            handle
                .emit_local_background_tasks
                .store(false, std::sync::atomic::Ordering::Release);
        }
        #[cfg(feature = "local-workspace")]
        if local_workspace_intent_present(arguments.meta.as_ref()) {
            self.mark_local_workspace_bound(session_id.clone());
        }
        self.maybe_spawn_interactive_trust_prompt(
            &session_id,
            cwd.as_path(),
            remote_settings.as_ref(),
        );
        let bridge_attach = BridgeAttach::NotAttached;
        let product_analytics = self.product_analytics_enabled();
        if product_analytics || distill_telemetry::external::is_active() {
            let sid = session_id.0.to_string();
            let ci = client_identifier.clone();
            let cv = self.client_version();
            let cwd_str = cwd.as_str().to_owned();
            let perm = if session_yolo_mode {
                distill_telemetry::enums::PermissionMode::AlwaysApprove
            } else if session_auto_mode
                && crate::util::config::auto_permission_mode_enabled_from_disk()
            {
                distill_telemetry::enums::PermissionMode::Auto
            } else {
                distill_telemetry::enums::PermissionMode::Ask
            };
            tokio::spawn(async move {
                let git = distill_telemetry::context::collect_git_context(&cwd_str);
                let ev = distill_telemetry::events::SessionNew {
                    session_id: sid,
                    client_identifier: ci,
                    client_version: cv,
                    is_git_repo: git.is_git_repo,
                    permission_mode: perm,
                };
                distill_telemetry::session_ctx::log_event_dual(product_analytics, ev);
            });
        }
        if let Some(model_id) = resolved_custom_model {
            self.report_setup_phase(SessionSetupPhase::ModelSwitch);
            let switch_effort = match effort_route {
                NewSessionEffort::Switch(effort) => Some(effort),
                NewSessionEffort::Spawn(_) | NewSessionEffort::None => None,
            };
            let switched = crate::timed!(log: "new_session: set_session_model", {
                crate::agent::handlers::model_switch::apply(
                    self,
                    acp::SetSessionModelRequest::new(session_id.clone(), acp::ModelId::new(model_id)),
                    crate::agent::handlers::model_switch::SwitchEffort::Set(switch_effort),
                    crate::agent::handlers::model_switch::ConfigNotice::Skip,
                )
                .await
            });
            match switched {
                Ok(_) => {
                    tracing::debug!(session_id = %session_id.0, "new_session: set_session_model")
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = %session_id.0,
                        error = ?err,
                        requested_effort = ?switch_effort,
                        "new_session: set_session_model failed; session keeps spawn defaults"
                    )
                }
            }
        }
        self.prewarm_final_model_base_url(
            &session_id,
            &session_sampling.base_url,
            origin_client.clone(),
        );
        if let Some(requested) = disallowed_custom {
            self.report_setup_phase(SessionSetupPhase::ModelNotAllowed);
            let current = self.models_manager.current_model_id();
            let reason = format!(
                "\"{requested}\": {}. This session is using \"{}\".",
                crate::agent::remote_config::allowlist_denied_message(&self.cfg.borrow()),
                current.0
            );
            self.send_model_auto_switched(
                &session_id,
                &acp::ModelId::new(requested),
                &current,
                &reason,
            )
            .await;
        }
        let indexed_roots = self.indexed_roots_for(cwd.as_path());
        self.report_setup_phase(SessionSetupPhase::GitDiscovery);
        let git_discovery_timer =
            crate::instrumentation_timer!("session.new_session.git_discovery");
        let (git_root, is_git_repo, discovery_failed) =
            match distill_workspace::session::git::discover_git_root(cwd.as_path()) {
                GitDiscoveryResult::Found(root) => {
                    let root_str = root.to_string_lossy().trim_end_matches('/').to_string();
                    (Some(root_str), true, false)
                }
                GitDiscoveryResult::NotARepo => {
                    tracing::debug!("new_session: not a git repository");
                    (None, false, false)
                }
                GitDiscoveryResult::DiscoveryFailed(e) => {
                    tracing::warn!(
                        error = %e,
                        cwd = %cwd.as_str(),
                        "new_session: git repo discovery failed unexpectedly"
                    );
                    (None, false, true)
                }
            };
        drop(git_discovery_timer);
        let (show_non_git_warning, feedback_enabled) = {
            let cfg = self.cfg.borrow();
            let show_non_git_warning = !is_git_repo
                && !discovery_failed
                && cfg
                    .remote_settings
                    .as_ref()
                    .and_then(|s| s.non_git_warning)
                    .unwrap_or(cfg.features.non_git_warning);
            let feedback_enabled = cfg.is_feedback_enabled();
            (show_non_git_warning, feedback_enabled)
        };
        distill_telemetry::unified_log::info(
            "session created",
            Some(session_id.0.as_ref()),
            Some(serde_json::json!({"cwd": cwd.as_str()})),
        );
        self.report_setup_phase(SessionSetupPhase::FinalizeResponse);
        let models = if is_chat_kind {
            chat_new_session_model_state(
                self.chat_modes.model_state().await,
                session_initial_model.filter(|_| matches!(bridge_attach, BridgeAttach::Spawned)),
            )
        } else {
            self.model_state(Some(&session_id))
        };
        self.report_setup_phase(SessionSetupPhase::ToolOverrides);
        let echo_timer = crate::instrumentation_timer!("session.new_session.tool_overrides_echo");
        let applied_tool_overrides = match self.session_handle_waiting_for_load(&session_id).await {
            Some(handle) if resolved_custom_model.is_none() => {
                spawn_snapshot_tool_overrides(&handle.spawn_snapshot)
            }
            Some(handle) => read_applied_tool_overrides(&handle.cmd_tx).await,
            None => {
                tracing::warn!(
                    session_id = %session_id.0,
                    "session/new toolOverrides echo: session handle not found"
                );
                None
            }
        };
        drop(echo_timer);
        let mut meta = serde_json::json!({
            "currentWorkingDirectory": cwd.as_str().to_owned(),
            "codebaseIndexed": indexed_roots,
            "isGitRepo": is_git_repo,
            "gitRoot": git_root,
            "showNonGitWarning": show_non_git_warning,
            "feedbackEnabled": feedback_enabled,
        });
        if let Some(obj) = meta.as_object_mut() {
            self.insert_session_config_meta(
                obj,
                &session_id,
                cwd.as_str().to_owned(),
                None,
                &models,
            );
            insert_applied_tool_overrides(obj, applied_tool_overrides.as_ref());
        }
        self.attach_status_line(&session_id, arguments.meta.as_ref(), init);
        self.attach_user_message_echo(&session_id, arguments.meta.as_ref(), init);
        #[cfg(all(feature = "local-workspace", unix))]
        local_ws_reap_guard.disarm();
        log_session_started(
            &session_id,
            SessionStartKind::New,
            session_started_at.elapsed(),
            false,
        );
        let config_options = self.acp_config_options(Some(&session_id), &models);
        self.report_setup_phase(SessionSetupPhase::ResponseReady);
        if let Some(meta) = meta.as_object_mut() {
            let (mode, choice) = self
                .resident_handle(&session_id)
                .map(|handle| (handle.execution_mode.load(), handle.execution_mode.choice()))
                .unwrap_or_default();
            meta.insert("executionMode".into(), serde_json::json!(mode));
            meta.insert("executionModeChoice".into(), serde_json::json!(choice));
            meta.insert(
                "ultracode".into(),
                serde_json::Value::Bool(mode == distill_tool_types::ExecutionMode::Ultracode),
            );
        }
        Ok(acp::NewSessionResponse::new(session_id)
            .models(Some(models))
            .config_options(Some(config_options))
            .meta(meta.as_object().cloned()))
    }
    pub(super) async fn load_session_inner(
        &self,
        arguments: acp::LoadSessionRequest,
    ) -> Result<acp::LoadSessionResponse, acp::Error> {
        self.attach_session(arguments, AttachOperation::Load).await
    }
    async fn attach_session(
        &self,
        arguments: acp::LoadSessionRequest,
        op: AttachOperation,
    ) -> Result<acp::LoadSessionResponse, acp::Error> {
        let _release = crate::heap_profile::ReleaseWhenIdle;
        let attach_started_at = std::time::Instant::now();
        let load_guard = self.begin_session_load(&arguments.session_id);
        reject_chat_kind_without_feature(arguments.meta.as_ref())?;
        let live_cwd = AbsPathBuf::new(arguments.cwd.clone())
            .map_err(|e| acp::Error::invalid_params().data(e.to_string()))?;
        let session_info = session_info_for(&arguments.session_id, &live_cwd);
        spawn_session_sweep(&session_info);
        self.sweep_dead_sessions();
        if !self.is_resident(&arguments.session_id) {
            self.drain_old_session_thread(&arguments.session_id).await;
        }
        tracing::debug!("Received load session request {arguments:?}");
        let init = self.initialize_request.get().ok_or_else(|| {
            acp::Error::invalid_params().data("initialize must be called before load_session")
        })?;
        self.seed_client_config_auth_if_available();
        let persist_data = arguments
            .meta
            .as_ref()
            .and_then(|m| m.get("x.ai/persist"))
            .cloned();
        let target_client_id = arguments
            .meta
            .as_ref()
            .and_then(|m| m.get("x.ai/leaderClientId"))
            .cloned();
        let acp::LoadSessionRequest {
            session_id,
            cwd,
            mcp_servers: client_mcp_servers,
            meta: request_meta,
            ..
        } = arguments;
        let worker_override =
            crate::extensions::session_worker_model::worker_from_meta(request_meta.as_ref())?;
        let worker_snapshot = crate::extensions::session_worker_model::config_worker_snapshot();
        let policy = AttachPolicy::resolve(op, request_meta.as_ref(), self.restore_code);
        let SessionWorkspace {
            cwd,
            remote_settings,
            initial_client_mcp_servers,
            mcp_servers,
            mcp_meta_config_map,
            trust_scan,
        } = self
            .resolve_workspace(&cwd, client_mcp_servers, request_meta.as_ref())
            .await?;
        let mut load_timer = crate::instrumentation_timer!("session.load_session");
        load_timer.with_field("session_id", session_id.0.as_ref());
        load_timer.with_field("cwd", cwd.as_str());
        let git_root = distill_workspace::session::git::find_git_root_from_path(cwd.as_path()).ok();
        if let Some(root) = git_root {
            tokio::task::spawn_blocking(move || {
                crate::session::worktree_pool::cleanup_stale_pool_worktrees(Some(&root));
            });
        }
        let session_exists = self.is_resident(&session_id);
        let no_replay = policy.no_replay;
        if session_exists {
            tracing::info!(
                session_id = %session_id.0,
                "Reconnect detected: flushing persistence buffer before replay"
            );
            if !no_replay && let Some(handle) = self.resident_handle(&session_id) {
                handle
                    .gateway_enabled
                    .store(false, std::sync::atomic::Ordering::Relaxed);
            }
            let mut flush_timer = crate::instrumentation_timer!("session.reconnect_flush");
            flush_timer.with_field("session_id", session_id.0.as_ref());
            if let Err(reason) = self.flush_session(&session_id).await {
                tracing::warn!(
                    session_id = %session_id.0,
                    reason,
                    "Reconnect flush failed"
                );
            }
            drop(flush_timer);
        }
        let initial_reasoning_effort = parse_reasoning_effort_meta(request_meta.as_ref());
        // The account's current catalog decides whether the saved model is still available.
        self.models_manager.subscription_models_settled().await;
        let origin_client = self.origin_client_info_from_meta(request_meta.as_ref());
        let main_meta = SessionMainMeta::from_meta(request_meta.as_ref())
            .with_cli_model(self.cfg.borrow().default_model_override.as_deref());
        let initial_model_id = main_meta
            .model_id
            .as_deref()
            .filter(|model| *model != "auto")
            .map(acp::ModelId::new)
            .unwrap_or_else(|| self.models_manager.current_model_id());
        let mut load_session_sampling = self.resolve_sampling_config_for_model(
            &initial_model_id,
            origin_client.clone(),
        );
        self.models_manager.apply_supported_effort(
            &mut load_session_sampling,
            initial_reasoning_effort,
            &session_id,
            EffortTarget::SummaryClient,
        );
        load_session_sampling.conversation_group_id = Some(
            crate::sampling::derive_conversation_group_id(session_id.0.as_ref()),
        );
        let requested = main_meta.model_id.as_deref();
        load_session_sampling = if requested == Some("auto") {
            crate::agent::account_routing::explicit_auto_config(&load_session_sampling, &self.models_manager.models()).await
        } else if requested.is_none() {
            match crate::agent::account_routing::restore_session_config(&session_info, &load_session_sampling, &self.models_manager.models()).await {
                Ok(Some(restored)) => Ok(restored), Ok(None) => crate::agent::account_routing::select_startup_config(&load_session_sampling, &self.models_manager.models(), false).await,
                Err(error) => Err(error),
            }
        } else {
            crate::agent::account_routing::select_startup_config(&load_session_sampling, &self.models_manager.models(), true).await
        }
        .map_err(|error| {
            crate::agent::account_routing::no_route_error(
                "Saved account route is unavailable",
                &error,
            )
        })?;
        let (summary_client, summary_model) = self.build_summary_client(&load_session_sampling)?;
        let title_utility_lane =
            self.build_title_utility_lane(&load_session_sampling, &summary_model);
        let relay_sync = self.start_relay_sync(&session_id, &session_info);
        let mut persistence_timer = crate::instrumentation_timer!("session.load");
        persistence_timer.with_field("session_id", session_id.0.as_ref());
        persistence_timer.with_subphase(distill_telemetry::startup::Subphase::SessionLoad);
        let backend = if self.build_registry_config().is_some() {
            Some(crate::remote::BackendClient::new().with_auth_manager(self.auth_manager.clone()))
        } else {
            None
        };
        let registry_title_sync = self.registry_title_sync();
        let (persistence_info, persistence) = crate::session::persistence::load_light(
            &session_info,
            backend.as_ref(),
            false,
            crate::session::persistence::SessionDeps {
                sampling_client: summary_client,
                utility_lane: title_utility_lane,
                storage_mode: self.storage_mode.get(),
                auth_manager: Some(self.auth_manager.clone()),
                relay_sync,
                gateway: Some(self.gateway.clone()),
                session_summary_model: summary_model,
                registry_title_sync,
                search_index: self.search_index_cell(),
                session_kind: None,
            },
        )
        .await
        .map_err(|e| crate::session::persistence::io_error_to_acp(&e))?;
        drop(persistence_timer);
        let crate::session::persistence::PersistedInfo {
            summary,
            chat_history,
            plan_state: _,
            plan_mode_state: persisted_plan_mode,
            updates_file_path,
            rewind_points_file_path,
            signals: persisted_signals,
            announcement_state: persisted_announcement_state,
            goal_mode_state: _persisted_goal_mode,
            workflow_runs: persisted_workflow_runs,
        } = persistence_info;
        let persisted_base_url = self
            .resolve_sampling_config_for_model(&summary.current_model_id, origin_client.clone())
            .base_url;
        spawn_sampler_transport_prewarm(&persisted_base_url);
        let restored =
            RestoredSignals::read(persisted_signals.as_ref(), persisted_plan_mode.as_ref());
        let _persisted_root_identity = match (
            summary
                .agent_id
                .as_deref()
                .and_then(distill_message_delivery_core::AgentId::parse),
            summary
                .attempt_id
                .as_deref()
                .and_then(distill_message_delivery_core::AttemptId::parse),
        ) {
            (Some(agent_id), Some(attempt_id)) => {
                Some(super::agent_directory::PendingRootIdentity {
                    agent_id,
                    attempt_id,
                    origin: crate::agent::roster::RosterOrigin::Local,
                })
            }
            _ => {
                tracing::warn!(session_id = %session_id.0, "persisted session identity was missing or invalid");
                None
            }
        };
        self.set_turn_number(&session_id, summary.next_trace_turn);
        tracing::info!(
            session_id = %session_id.0,
            next_trace_turn = summary.next_trace_turn,
            "Loaded session telemetry turn counter from persistence"
        );
        let cursor = request_meta
            .as_ref()
            .and_then(|m| m.get("cursor"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let session_yolo_mode = request_meta
            .as_ref()
            .and_then(|m| m.get("yoloMode"))
            .and_then(|v| v.as_bool())
            .unwrap_or(self.default_yolo_mode);
        let session_auto_mode = crate::session::auto_mode::resolve_session_auto_mode(
            request_meta.as_ref(),
            self.default_auto_mode,
            session_yolo_mode,
        );
        #[allow(unused_variables)]
        let session_computer_sessions = resolve_session_computer_sessions(request_meta.as_ref())?;
        let code_restore_info = self
            .restore_session_code(&session_id, &cwd, &summary, policy.restore_code)
            .await;
        let load_envrc = {
            let skip_envrc = request_meta
                .as_ref()
                .and_then(|m| m.get("x.ai/skip_envrc"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if skip_envrc {
                false
            } else {
                self.cfg.borrow().session.load_envrc.unwrap_or(true)
            }
        };
        let envrc = if !load_envrc {
            Some(distill_workspace::envrc::spawn_envrc_load(
                cwd.as_path().to_path_buf(),
                false,
            ))
        } else if session_exists {
            None
        } else {
            Some(distill_workspace::envrc::spawn_envrc_load(
                cwd.as_path().to_path_buf(),
                folder_trust::project_scope_allowed(cwd.as_path()),
            ))
        };
        let gateway_backed = session_computer_sessions
            .as_ref()
            .is_some_and(|sessions| !sessions.is_empty());
        if gateway_backed && let Some(handle) = self.resident_handle(&session_id) {
            handle
                .emit_local_background_tasks
                .store(false, std::sync::atomic::Ordering::Release);
        }
        let (initial_total_tokens, unfinished_subagents) = self
            .replay_transcript_gate(
                &session_id,
                &cwd,
                &updates_file_path,
                ReplayRouting {
                    persist_data: persist_data.as_ref(),
                    target_client_id: target_client_id.as_ref(),
                    cursor: cursor.as_deref(),
                },
                no_replay,
                gateway_backed,
            )
            .await?;
        self.attach_status_line(&session_id, request_meta.as_ref(), init);
        self.attach_user_message_echo(&session_id, request_meta.as_ref(), init);
        let ClientCaps {
            code_nav: client_code_nav_enabled,
            terminal: client_terminal,
            fs_read: client_fs_read,
            fs_write: client_fs_write,
        } = self.resolve_client_caps(request_meta.as_ref(), init);
        let prompt_display_cwd = request_meta
            .as_ref()
            .and_then(|m| m.get("x.ai/display_cwd"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| summary.prompt_display_cwd.clone());
        let restored_from_disk = if !self.is_resident(&session_id) {
            tracing::info!(
                session_id = %session_id.0,
                "load_session: spawning new session actor (session not in memory)"
            );
            let minted_identity = crate::session::persistence::mint_loaded_session_identity(
                summary.agent_id.as_deref(),
            );
            let cold_root_identity = super::agent_directory::PendingRootIdentity::parse(
                minted_identity.clone(),
                crate::agent::roster::RosterOrigin::Local,
            );
            let _ = persistence.tx.send(
                crate::session::persistence::PersistenceMsg::SetRemoteAgentId(
                    minted_identity.agent_id.clone(),
                ),
            );
            let mut spawn_timer = crate::instrumentation_timer!("session.spawn");
            spawn_timer.with_field("session_id", session_id.0.as_ref());
            spawn_timer.with_subphase(distill_telemetry::startup::Subphase::SessionSpawn);
            let prefetch =
                crate::session::session_create_prefetch::SessionCreatePrefetch::launch_from_meta(
                    cwd.as_path(),
                    trust_scan,
                    self.plugin_registry_handle.clone(),
                    request_meta.as_ref(),
                );
            let persisted_agent_name: Option<String> = summary.agent_name.clone().or_else(|| {
                self.resolve_model_id(&summary.current_model_id)
                    .ok()
                    .map(|m| m.info().agent_type.clone())
            });
            let worker_state = crate::session::handle::new_session_worker_state();
            crate::extensions::session_worker_model::apply_meta_or_snapshot(
                &worker_state,
                worker_override,
                worker_snapshot,
            );
            let load_is_current = self
                .spawn_and_register_session(
                    init,
                    SessionSpawnOptions {
                        session_info: session_info.clone(),
                        cwd: cwd.clone(),
                        mcp_servers,
                        initial_client_mcp_servers,
                        mcp_meta_config_map,
                        persistence,
                        root_identity: cold_root_identity,
                        attach_waiter: Some(&load_guard.rx),
                        chat_history,
                        rewind_points_file_path,
                        initial_total_tokens,
                        origin_client: origin_client.clone(),
                        client_code_nav_enabled,
                        client_terminal,
                        client_fs_read,
                        client_fs_write,
                        envrc,
                        persisted_signals,
                        persisted_plan_mode,
                        persisted_goal_mode: _persisted_goal_mode,
                        persisted_workflow_runs,
                        persisted_announcement_state,
                        session_meta: request_meta.as_ref(),
                        model_agent_type: persisted_agent_name.as_deref(),
                        session_model_id: summary.current_model_id.clone(),
                        initial_reasoning_effort: None,
                        jev_effort_auto: None,
                        worker_override: worker_state,
                        session_yolo_mode,
                        session_auto_mode: session_auto_mode && !session_yolo_mode,
                        prompt_display_cwd,
                        is_headless: summary.is_headless(),
                        is_chat_kind: false,
                        prefetch: Some(prefetch),
                    },
                    Some(distill_telemetry::startup::SpawnTraceContext::new(
                        spawn_timer.subphase_span(),
                        tracing::Span::current(),
                    )),
                )
                .await?;
            if !load_is_current {
                return Err(acp::Error::invalid_params().data("session load was superseded"));
            }
            self.prewarm_final_model_base_url(
                &session_id,
                &persisted_base_url,
                origin_client.clone(),
            );
            drop(spawn_timer);
            true
        } else {
            self.await_adopted_identity_stamp(&session_id).await?;
            tracing::info!(
                session_id = %session_id.0,
                mcp_server_count = mcp_servers.len(),
                "load_session: reconnecting to existing session, updating MCP servers"
            );
            let attach_hints = explicit_startup_hints(request_meta.as_ref());
            self.with_resident_mut(&session_id, |handle| {
                handle.initial_client_mcp_servers = initial_client_mcp_servers;
                if let Some(hints) = attach_hints {
                    let _ =
                        handle
                            .cmd_tx
                            .send(crate::session::SessionCommand::UpdateAttachPolicy {
                                startup_hints: Box::new(hints),
                            });
                }
                let (tx, _rx) = tokio::sync::oneshot::channel();
                let _ = handle
                    .cmd_tx
                    .send(crate::session::SessionCommand::UpdateMcpServers {
                        mcp_servers,
                        respond_to: tx,
                    });
            });
            if let Some(handle) = self.resident_handle(&session_id) {
                let previous = handle.worker_override.read().clone();
                crate::extensions::session_worker_model::apply_meta_or_snapshot(
                    &handle.worker_override,
                    worker_override,
                    worker_snapshot,
                );
                if *handle.worker_override.read() != previous {
                    let _ = handle.cmd_tx.send(SessionCommand::RefreshWorkerPrompt);
                }
            }
            false
        };
        if gateway_backed {
            if let Some(handle) = self.resident_handle(&session_id) {
                handle
                    .emit_local_background_tasks
                    .store(false, std::sync::atomic::Ordering::Release);
            }
            tracing::debug!(
                session_id = %session_id.0,
                "skipping local background_tasks snapshot for gateway-backed session"
            );
        } else {
            self.emit_background_tasks_snapshot_and_wait(&session_id)
                .await;
        }
        {
            let init_meta = self
                .initialize_request
                .get()
                .and_then(|init| init.meta.as_ref());
            if let Some(handle) = self.resident_handle(&session_id) {
                enqueue_replace_system_prompt_override(
                    &handle.cmd_tx,
                    request_meta.as_ref(),
                    init_meta,
                );
            }
        }
        if let Some(hooks) = crate::extensions::hooks::reconnect_client_hooks(request_meta.as_ref())
            && let Some(handle) = self.resident_handle(&session_id)
        {
            handle.set_client_hooks(hooks);
        }
        #[allow(unused_variables)]
        let local_transcript_rendered = !no_replay
            && updates_file_path
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .is_some_and(|m| m.len() > 0);
        self.refresh_reconnect_session_state(
            &session_id,
            client_code_nav_enabled,
            session_yolo_mode,
            session_auto_mode,
        );
        self.maybe_spawn_interactive_trust_prompt(
            &session_id,
            cwd.as_path(),
            remote_settings.as_ref(),
        );
        self.heal_orphaned_subagents(&session_id, &unfinished_subagents)
            .await;
        self.restore_persisted_model(
            &session_id,
            &summary,
            initial_reasoning_effort,
            &main_meta,
        )
        .await;
        if let Some(handle) = self.resident_handle(&session_id)
            && let Some(mut sampling) = handle.chat_state_handle.get_sampling_config().await
        {
            crate::extensions::session_worker_model::pin_from_meta(
                &mut sampling.extra_headers,
                request_meta.as_ref(),
                requested == Some("auto"),
            );
            crate::agent::account_routing::save_session_config(
                &handle.info,
                &distill_sampler::SamplerConfig {
                    extra_headers: sampling.extra_headers.clone(),
                    reasoning_effort: sampling.reasoning_effort,
                    ..Default::default()
                },
            )
            .map_err(|_| {
                acp::Error::internal_error().data("Could not persist worker account pin")
            })?;
            handle.chat_state_handle.update_sampling_config(sampling);
        }
        let (model_state, mut response_meta) = self
            .build_attach_response_meta(&session_id, &summary, persist_data, code_restore_info)
            .await;
        distill_telemetry::unified_log::info("session loaded", Some(session_id.0.as_ref()), None);
        let config_options = self.acp_config_options(Some(&session_id), &model_state);
        if let Some(meta) = response_meta.as_object_mut() {
            let (mode, choice) = self
                .resident_handle(&session_id)
                .map(|handle| (handle.execution_mode.load(), handle.execution_mode.choice()))
                .unwrap_or_default();
            meta.insert("executionMode".into(), serde_json::json!(mode));
            meta.insert("executionModeChoice".into(), serde_json::json!(choice));
            meta.insert(
                "ultracode".into(),
                serde_json::Value::Bool(mode == distill_tool_types::ExecutionMode::Ultracode),
            );
        }
        let response = acp::LoadSessionResponse::new()
            .models(Some(model_state))
            .config_options(Some(config_options))
            .meta(response_meta.as_object().cloned());
        if let Some(handle) = self.resident_handle(&session_id) {
            let _ = handle.cmd_tx.send(SessionCommand::AdvertiseCommands {
                trigger: crate::session::AdvertiseTrigger::SessionLoad,
            });
            if restored.awaiting_plan_approval {
                let _ = handle.cmd_tx.send(SessionCommand::RestorePlanApproval);
            }
        }
        if self.product_analytics_enabled() {
            log_event(distill_telemetry::events::SessionLoad {
                session_id: session_id.0.to_string(),
                compaction_count: restored.compaction_count,
                turn_count: restored.turn_count,
                tool_call_count: restored.tool_call_count,
                plan_mode_state: restored.plan_mode_state,
                permission_mode: if session_yolo_mode {
                    distill_telemetry::enums::PermissionMode::AlwaysApprove
                } else if session_auto_mode
                    && crate::util::config::auto_permission_mode_enabled_from_disk()
                {
                    distill_telemetry::enums::PermissionMode::Auto
                } else {
                    distill_telemetry::enums::PermissionMode::Ask
                },
                model_id: summary.current_model_id.0.to_string(),
                restored_from_disk: true,
            });
        }
        log_session_started(
            &session_id,
            op.start_kind(),
            attach_started_at.elapsed(),
            restored_from_disk,
        );
        Ok(response)
    }
    /// Refuses a cwd that is neither a grok worktree nor the session's own, so it cannot detach a real checkout.
    async fn restore_session_code(
        &self,
        session_id: &acp::SessionId,
        cwd: &AbsPathBuf,
        summary: &crate::session::persistence::Summary,
        restore_code_requested: bool,
    ) -> Option<serde_json::Value> {
        let registry_client_for_restore = self.session_registry_client();
        if restore_code_requested && registry_client_for_restore.is_none() {
            distill_workspace::session::git::warn_registry_disabled_restore(session_id.0.as_ref());
        }
        let restore_checkout_allowed =
            distill_workspace::session::git::restore_code_checkout_allowed(
                cwd.as_path(),
                Some(summary.info.cwd.as_str()),
            );
        if restore_code_requested
            && !restore_checkout_allowed
            && let Some(ref target_sha) = summary.head_commit
        {
            tracing::warn!(
                target: distill_workspace::session::git::RESTORE_CODE_LOG,
                session_id = %session_id.0,
                supplied_cwd = %cwd.as_str(),
                persisted_cwd = %summary.info.cwd,
                target_sha = %target_sha,
                "restore_code: skipping session HEAD checkout — supplied cwd is neither a grok worktree nor the session's persisted cwd (refusing to detach the source repo)"
            );
            distill_telemetry::unified_log::warn(
                "restore_code: skipped session HEAD checkout (unsafe cwd)",
                Some(session_id.0.as_ref()),
                Some(serde_json::json!({
                    "supplied_cwd": cwd.as_str(),
                    "persisted_cwd": summary.info.cwd,
                    "target_sha": target_sha,
                })),
            );
        }
        let mut code_restore_info: Option<serde_json::Value> = None;
        if restore_code_requested
            && restore_checkout_allowed
            && let Some(ref target_sha) = summary.head_commit
        {
            use distill_workspace::session::git::RestoreKind;
            let outcome = distill_workspace::session::git::checkout_session_commit(
                cwd.as_path(),
                target_sha,
                true,
                session_id.0.as_ref(),
            )
            .await;
            let kind = if !outcome.checked_out {
                RestoreKind::CheckoutFailed
            } else {
                match registry_client_for_restore {
                    None => RestoreKind::RegistryOff,
                    Some(registry_client) => {
                        let _ = registry_client;
                        RestoreKind::RegistryOff
                    }
                }
            };
            code_restore_info =
                crate::agent::restore_code::build_code_restore_meta(target_sha, &outcome, kind);
        }
        code_restore_info
    }
    /// Replay-gate phase: replay the transcript (unless `no_replay`), reopen the live-output gate, drain deltas so replay precedes the response.
    /// Stale-task reconciliation runs even under `no_replay`: it corrects state.
    async fn replay_transcript_gate(
        &self,
        session_id: &acp::SessionId,
        cwd: &AbsPathBuf,
        updates_file_path: &Option<PathBuf>,
        routing: ReplayRouting<'_>,
        no_replay: bool,
        skip_local_background_tasks_replay: bool,
    ) -> Result<(u64, Vec<crate::session::storage::UnfinishedSubagent>), acp::Error> {
        let session_id = session_id.clone();
        let cwd = cwd.clone();
        let updates_file_path = updates_file_path.clone();
        let persist_data = routing.persist_data.cloned();
        let target_client_id = routing.target_client_id.cloned();
        let cursor = routing.cursor.map(str::to_string);
        let (initial_total_tokens, delta_completions, unfinished_subagents) = if no_replay {
            tracing::info!(
                session_id = %session_id.0,
                "Skipping session replay (session/resume, or a noReplay load)"
            );
            (
                Self::extract_initial_tokens_from_updates(&updates_file_path),
                Vec::new(),
                Vec::new(),
            )
        } else {
            let (tokens, replay_end_offset, unfinished_subagents) = self
                .replay_session_updates(
                    &session_id,
                    &cwd,
                    &updates_file_path,
                    persist_data.as_ref(),
                    target_client_id.as_ref(),
                    cursor.as_deref(),
                    skip_local_background_tasks_replay,
                )
                .await?;
            let cursor_mark_replay = cursor.is_none();
            let _timer = crate::instrumentation_timer!("session.delta_flush_replay");
            let completions = match self.flush_session(&session_id).await {
                Ok(()) => self.replay_session_updates_from_offset_enqueue(
                    &session_id,
                    &updates_file_path,
                    replay_end_offset,
                    persist_data.as_ref(),
                    target_client_id.as_ref(),
                    cursor_mark_replay,
                    skip_local_background_tasks_replay,
                ),
                Err(reason) => {
                    tracing::warn!(
                        session_id = %session_id.0,
                        reason,
                        "Post-replay flush failed, skipping delta replay"
                    );
                    Vec::new()
                }
            };
            (tokens, completions, unfinished_subagents)
        };
        if let Some(handle) = self.resident_handle(&session_id) {
            handle
                .gateway_enabled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        for rx in delta_completions {
            let _ = rx.await;
        }
        let reconcile_completions = {
            let _timer = crate::instrumentation_timer!("session.reconcile_stale_tasks");
            self.reconcile_stale_background_tasks(&session_id, &updates_file_path)
        };
        for rx in reconcile_completions {
            let _ = rx.await;
        }
        Ok((initial_total_tokens, unfinished_subagents))
    }
    /// Enqueue a persist+broadcast of the live *local* list before `session/load`
    /// returns. Cold spawn has an empty registry, so this writes `tasks: []` and
    /// supersedes a stale persisted Running snapshot. Not used for gateway-backed
    /// sessions (remote task state is separate).
    async fn emit_background_tasks_snapshot_and_wait(&self, session_id: &acp::SessionId) {
        let Some(handle) = self.resident_handle(session_id) else {
            tracing::warn!(
                session_id = %session_id.0,
                "skipping background_tasks snapshot: session is not resident"
            );
            return;
        };
        let (respond_to, rx) = tokio::sync::oneshot::channel();
        if handle
            .cmd_tx
            .send(SessionCommand::EmitBackgroundTasksSnapshot {
                respond_to: Some(respond_to),
                pending: None,
            })
            .is_err()
        {
            tracing::warn!(
                session_id = %session_id.0,
                "skipping background_tasks snapshot: session command channel closed"
            );
            return;
        }
        if tokio::time::timeout(BACKGROUND_TASKS_SNAPSHOT_ACK_BUDGET, rx)
            .await
            .is_err()
        {
            tracing::warn!(
                session_id = %session_id.0,
                "background_tasks snapshot timed out before session/load returned"
            );
        }
    }
    /// Reconnect phase: re-apply per-client capability and permission state
    /// to the resident handle, which still reflects the client that spawned it.
    fn refresh_reconnect_session_state(
        &self,
        session_id: &acp::SessionId,
        client_code_nav_enabled: bool,
        session_yolo_mode: bool,
        session_auto_mode: bool,
    ) {
        let session_id = session_id.clone();
        self.with_resident_mut(&session_id, |handle| {
            handle.code_nav_enabled = client_code_nav_enabled;
            if session_yolo_mode && !handle.yolo_mode {
                tracing::debug!(
                    session_id = %session_id.0,
                    "Setting YOLO mode on reconnect from load_session request metadata"
                );
                handle.yolo_mode = true;
                let _ = handle
                    .cmd_tx
                    .send(SessionCommand::SetYoloMode { enabled: true });
            }
            if session_auto_mode
                && !session_yolo_mode
                && crate::util::config::auto_permission_mode_enabled_from_disk()
            {
                tracing::debug!(
                    session_id = %session_id.0,
                    "Setting auto mode on reconnect from load_session request metadata"
                );
                handle.yolo_mode = false;
                let _ = handle
                    .cmd_tx
                    .send(SessionCommand::SetAutoMode { enabled: true });
            }
        });
    }
    /// Heal crash-orphaned subagents from both sources (replayed spawns with no finish, on-disk `running` metas).
    /// The pass is keyed by id so a double orphan heals once.
    /// Runs under `noReplay` too, and persists: skipping corrupts disk.
    async fn heal_orphaned_subagents(
        &self,
        session_id: &acp::SessionId,
        unfinished_subagents: &[crate::session::storage::UnfinishedSubagent],
    ) {
        let session_id = session_id.clone();
        let orphan_parent = self
            .resident_handle(&session_id)
            .map(|handle| (handle.cmd_tx.clone(), handle.info.cwd.clone()));
        if let Some((parent_cmd_tx, session_cwd)) = orphan_parent {
            let session_dir = crate::session::persistence::session_dir(&SessionInfo {
                id: session_id.clone(),
                cwd: session_cwd,
            });
            crate::agent::subagent::reconcile_orphaned_subagents_with_backend(
                unfinished_subagents,
                &distill_tools::implementations::distill::task::backend::ChannelBackend::new(
                    self.subagent_event_tx.event_sender().0,
                ),
                &session_dir,
                session_id.0.as_ref(),
                &self.gateway,
                Some(&parent_cmd_tx),
                crate::agent::subagent::ORPHAN_RECONCILE_REASON,
                self.session_registry.live_orphan_heal_lock(&session_id),
            )
            .await;
        }
    }
    /// Model-restore phase: point the actor at the persisted model without writing the global `current_model_id` (shared across leader clients).
    /// A vanished model falls back within its family, or blocks prompts.
    pub(super) async fn restore_persisted_model(
        &self,
        session_id: &acp::SessionId,
        summary: &crate::session::persistence::Summary,
        initial_reasoning_effort: Option<ReasoningEffort>,
        main_meta: &SessionMainMeta,
    ) {
        let session_id = session_id.clone();
        // A worker-only attach keeps the account route already restored at admission.
        if main_meta.model_id.is_none()
            && main_meta.effort.is_none()
            && main_meta.auto.is_none()
            && let Some(handle) = self.resident_handle(&session_id)
            && let Some(sampling) = handle.chat_state_handle.get_sampling_config().await
            && sampling.extra_headers.contains_key(crate::agent::account_routing::ROUTE_HEADER)
        {
            return;
        }
        let persisted_model = summary.current_model_id.clone();
        let models = self.models_manager.models();
        let available = self.models_manager.available();
        self.session_registry.take_unavailable_model(&session_id);
        let resolved_catalog_key = resolve_catalog_key(&models, &persisted_model);
        tracing::debug!(
            session_id = %session_id.0,
            persisted = %persisted_model.0,
            resolved_catalog_key = ?resolved_catalog_key.as_ref().map(|k| k.0.as_ref()),
            available_count = available.len(),
            contains_persisted = available.contains_key(&persisted_model),
            available_keys = ?available.keys().take(10).collect::<Vec<_>>(),
            "load_session: restoring persisted model (debug)"
        );
        let is_distill = persisted_model.0.starts_with("Distill");
        let same_family_fallback = if is_distill {
            available
                .keys()
                .find(|id| id.0.starts_with("Distill"))
                .cloned()
        } else {
            available
                .keys()
                .find(|id| !id.0.starts_with("Distill"))
                .cloned()
        };
        let selectable_catalog_key =
            selectable_catalog_key_for_persisted(&models, &available, &persisted_model);
        // A model the client asked for on this load wins over the persisted one.
        let requested_model = main_meta.model_id.as_deref().and_then(|requested| {
            // Auto is a logical choice handled by model_switch, not a catalog entry.
            if requested == "auto" {
                return Some(acp::ModelId::new(requested));
            }
            match self.resolve_model_id(&acp::ModelId::new(requested)) {
                Ok(model) if model.info.user_selectable => Some(acp::ModelId::new(requested)),
                _ => {
                    tracing::warn!(
                        session_id = %session_id.0,
                        requested_model = requested,
                        "load_session: requested model unavailable; restoring the persisted model"
                    );
                    None
                }
            }
        });
        let model_id = if let Some(requested) = requested_model {
            requested
        } else if let Some(catalog_key) = selectable_catalog_key {
            if catalog_key != persisted_model {
                tracing::info!(
                    session_id = %session_id.0,
                    persisted = %persisted_model.0,
                    catalog_key = %catalog_key.0,
                    "load_session: mapped persisted routing slug to catalog key"
                );
                distill_telemetry::unified_log::info(
                    "load_session: mapped persisted routing slug to catalog key",
                    Some(session_id.0.as_ref()),
                    Some(serde_json::json!({
                        "persisted_model": persisted_model.0.as_ref(),
                        "catalog_key": catalog_key.0.as_ref(),
                    })),
                );
            }
            catalog_key
        } else if available.is_empty() {
            tracing::warn!(
                session_id = %session_id.0,
                persisted = %persisted_model.0,
                "load_session: model catalog empty at load; keeping persisted model unverified (catalog fetch may still be in flight)"
            );
            distill_telemetry::unified_log::warn(
                "load_session: model catalog empty, keeping persisted model unverified",
                Some(session_id.0.as_ref()),
                Some(serde_json::json!({
                    "persisted_model": persisted_model.0.as_ref(),
                })),
            );
            persisted_model
        } else if let Some(fallback) = same_family_fallback {
            tracing::warn!(
                session_id = %session_id.0,
                previous = %persisted_model.0,
                new = %fallback.0,
                "Persisted model no longer available, auto-switching within family"
            );
            let reason = format!(
                "Model \"{}\" is no longer available for your account.",
                persisted_model.0,
            );
            self.send_model_auto_switched(&session_id, &persisted_model, &fallback, &reason)
                .await;
            fallback
        } else {
            let fallback = available
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| persisted_model.clone());
            tracing::warn!(
                session_id = %session_id.0,
                previous = %persisted_model.0,
                fallback = %fallback.0,
                available_count = available.len(),
                available_keys = ?available.keys().take(10).collect::<Vec<_>>(),
                "Persisted model no longer available, no same-family fallback — blocking prompts for this session"
            );
            distill_telemetry::unified_log::warn(
                "load_session: persisted model unavailable, no same-family fallback",
                Some(session_id.0.as_ref()),
                Some(serde_json::json!({
                    "persisted_model": persisted_model.0.as_ref(),
                    "fallback_model": fallback.0.as_ref(),
                    "available_count": available.len(),
                })),
            );
            let reason = format!(
                "Model \"{}\" is no longer available. Please start a new session.",
                persisted_model.0,
            );
            let empty_id = acp::ModelId::new(String::new());
            self.send_model_auto_switched(&session_id, &persisted_model, &empty_id, &reason)
                .await;
            self.session_registry
                .set_unavailable_model(&session_id, persisted_model.clone());
            fallback
        };
        tracing::debug!(
            session_id = %session_id.0,
            final_model_id = %model_id.0,
            "load_session: resolved final model_id for set_session_model"
        );
        {
            let _timer = crate::instrumentation_timer!("session.restore_model");
            let restore_effort = initial_reasoning_effort.or(summary.reasoning_effort);
            if let Err(err) = crate::agent::handlers::model_switch::apply(
                self,
                acp::SetSessionModelRequest::new(session_id.to_owned(), model_id)
                    .meta(main_meta.switch_meta()),
                crate::agent::handlers::model_switch::SwitchEffort::Set(restore_effort),
                crate::agent::handlers::model_switch::ConfigNotice::Skip,
            )
            .await
            {
                tracing::warn!(
                    session_id = %session_id.0,
                    error = ?err,
                    "load_session: restoring persisted model/effort failed; session keeps spawn defaults"
                );
            }
        }
    }
    /// Response phase: assemble the attach `_meta`, including the running prompt id a mid-turn loader adopts to pass the `session/update` gate.
    async fn build_attach_response_meta(
        &self,
        session_id: &acp::SessionId,
        summary: &crate::session::persistence::Summary,
        persist_data: Option<serde_json::Value>,
        code_restore_info: Option<serde_json::Value>,
    ) -> (acp::SessionModelState, serde_json::Value) {
        let session_id = session_id.clone();
        let mut response_meta_map = serde_json::Map::new();
        response_meta_map.insert("sessionId".to_string(), serde_json::json!(session_id));
        if let Some(persist) = persist_data {
            response_meta_map.insert("x.ai/persist".to_string(), persist);
        }
        let session_cwd = self
            .resident_handle(&session_id)
            .map(|h| h.info.cwd.clone());
        let indexed_roots = session_cwd
            .as_deref()
            .map(|c| self.indexed_roots_for(std::path::Path::new(c)))
            .unwrap_or_default();
        response_meta_map.insert(
            "codebaseIndexed".to_string(),
            serde_json::json!(indexed_roots),
        );
        if summary.head_commit.is_some()
            && let Some(ref cwd) = session_cwd
            && summary.git_root_dir.as_deref().is_none_or(|root| {
                distill_workspace::session::git::find_git_root_from_path(std::path::Path::new(
                    cwd.as_str(),
                ))
                .ok()
                .is_some_and(|current_root| current_root == std::path::Path::new(root))
            })
        {
            let mut git_scan_timer = crate::instrumentation_timer!("session.git_divergence");
            git_scan_timer.with_subphase(distill_telemetry::startup::Subphase::SessionGitScan);
            git_scan_timer.with_field("git_op", "rev_parse_head");
            let cwd_path = std::path::Path::new(cwd.as_str());
            let current_head =
                distill_workspace::session::git::git_cli(cwd_path, &["rev-parse", "HEAD"])
                    .await
                    .ok();
            if let Some(divergence) = distill_workspace::session::git::detect_head_divergence(
                summary.head_commit.as_deref(),
                summary.head_branch.as_deref(),
                current_head.as_deref(),
            ) {
                response_meta_map
                    .insert("gitDivergence".to_string(), serde_json::json!(divergence));
            }
        }
        if let Some(info) = code_restore_info {
            response_meta_map.insert("codeRestore".to_string(), info);
        }
        if let Some(running_prompt_id) = self
            .resident_handle(&session_id)
            .and_then(|h| h.current_prompt_id.lock().ok().and_then(|g| g.clone()))
        {
            response_meta_map.insert(
                "x.ai/runningPromptId".to_string(),
                serde_json::json!(running_prompt_id),
            );
        }
        let model_state = self.model_state(Some(&session_id));
        self.insert_session_config_meta(
            &mut response_meta_map,
            &session_id,
            session_cwd.clone().unwrap_or_default(),
            summary.display_title_opt(),
            &model_state,
        );
        let applied_tool_overrides = {
            let cmd_tx = self
                .resident_handle(&session_id)
                .map(|handle| handle.cmd_tx.clone());
            match cmd_tx {
                Some(cmd_tx) => read_applied_tool_overrides(&cmd_tx).await,
                None => {
                    tracing::warn!(
                        session_id = %session_id.0,
                        "session/load toolOverrides echo: session handle not found"
                    );
                    None
                }
            }
        };
        insert_applied_tool_overrides(&mut response_meta_map, applied_tool_overrides.as_ref());
        let response_meta = serde_json::Value::Object(response_meta_map);
        (model_state, response_meta)
    }
    pub(super) async fn resume_session_inner(
        &self,
        args: acp::ResumeSessionRequest,
    ) -> Result<acp::ResumeSessionResponse, acp::Error> {
        tracing::info!(session_id = %args.session_id.0, "session/resume");
        if !args.additional_directories.is_empty() {
            return Err(acp::Error::invalid_params().data(RESUME_REFUSES_EXTRA_DIRS));
        }
        if crate::agent::chat_modes::process_chat_mode_enabled()
            || ChatKindClaim::from_meta(args.meta.as_ref()).resolve(self, &args.session_id)
                == SessionKind::Chat
        {
            return Err(acp::Error::invalid_params().data(RESUME_REFUSES_CHAT));
        }
        let loaded = self
            .attach_session(load_request_for_resume(args), AttachOperation::Resume)
            .await?;
        Ok(acp::ResumeSessionResponse::new()
            .modes(loaded.modes)
            .models(loaded.models)
            .config_options(loaded.config_options)
            .meta(loaded.meta))
    }
    /// Closing an inactive session succeeds: the spec permits either, and closes race disconnect-driven eviction routinely.
    pub(super) async fn close_session_inner(
        &self,
        args: acp::CloseSessionRequest,
    ) -> Result<acp::CloseSessionResponse, acp::Error> {
        let outcome = self.close_active_session(&args.session_id).await;
        tracing::info!(
            session_id = %args.session_id.0,
            ?outcome,
            "session/close"
        );
        let mut meta = acp::Meta::new();
        meta.insert(
            "x.ai/closeOutcome".to_string(),
            serde_json::json!(outcome.wire_str()),
        );
        Ok(acp::CloseSessionResponse::new().meta(meta))
    }
}
/// Reshape a resume into the load request that backs it.
/// Policy is not encoded here: it rides on [`AttachOperation::Resume`].
/// A client thus cannot spoof it, and a reader does not have to trace a `_meta` key to find it.
pub(super) fn load_request_for_resume(args: acp::ResumeSessionRequest) -> acp::LoadSessionRequest {
    let acp::ResumeSessionRequest {
        session_id,
        cwd,
        mcp_servers,
        meta,
        ..
    } = args;
    acp::LoadSessionRequest::new(session_id, cwd)
        .mcp_servers(mcp_servers)
        .meta(meta.unwrap_or_default())
}
#[cfg(test)]
mod session_kind_claim_tests {
    use super::parse_client_session_kind;
    use agent_client_protocol as acp;
    fn meta(kind: serde_json::Value) -> acp::Meta {
        let mut m = acp::Meta::new();
        m.insert("sessionKind".into(), kind);
        m
    }
    #[test]
    fn absent_or_untyped_kind_is_none() {
        assert_eq!(parse_client_session_kind(None).unwrap(), None);
        assert_eq!(
            parse_client_session_kind(Some(&acp::Meta::new())).unwrap(),
            None
        );
        assert_eq!(
            parse_client_session_kind(Some(&meta(serde_json::json!(7)))).unwrap(),
            None
        );
    }
    #[test]
    fn headless_is_the_only_accepted_claim() {
        assert_eq!(
            parse_client_session_kind(Some(&meta(serde_json::json!("headless")))).unwrap(),
            Some("headless".to_owned())
        );
        let mut snake = acp::Meta::new();
        snake.insert("session_kind".into(), serde_json::json!("headless"));
        assert_eq!(
            parse_client_session_kind(Some(&snake)).unwrap(),
            Some("headless".to_owned())
        );
    }
    #[test]
    fn reserved_subagent_claims_are_invalid_params() {
        for kind in [
            "subagent",
            "subagent_fork",
            "subagent_resume",
            "subagent_future",
        ] {
            let error = parse_client_session_kind(Some(&meta(serde_json::json!(kind))))
                .expect_err("reserved claims must be rejected");
            assert_eq!(error.code, acp::ErrorCode::InvalidParams, "{kind}");
        }
    }
    #[test]
    fn unknown_non_reserved_claims_are_ignored() {
        for kind in ["fork", "worktree", "future"] {
            assert_eq!(
                parse_client_session_kind(Some(&meta(serde_json::json!(kind)))).unwrap(),
                None,
                "{kind} must not be stamped"
            );
        }
    }
}
