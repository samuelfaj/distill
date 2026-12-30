// Modified for Distill by Samuel Fajreldines, 2026.
//! Session lifecycle, roster deltas, and the idle-session supervisor for [`MvpAgent`].
//! Lives inside `mvp_agent` (`use super::*`) so the `impl` block keeps access to `MvpAgent`'s private fields.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]
use super::*;
use distill_tools::registry::types::FinalizedToolset;
/// Bound on close's wait for a prompt still in intake.
pub(super) const CLOSE_INTAKE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Who releases a workspace binding: the session's owner outright, or a rolled-back install that
/// releases only while the toolset bound for it at install is still the bound one.
enum WorkspaceBindingOwner {
    Session,
    Install(Option<Arc<FinalizedToolset>>),
}
/// Bound on close's wait for an in-flight attach.
const CLOSE_ATTACH_SETTLE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// Cap on the sum of every close wait.
pub(super) const CLOSE_TOTAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);
/// Bound on delete's wait for the subagent coordinator to drain a session's children.
/// Separate from [`DRAIN_OLD_THREAD_WAIT`] (which bounds waiting out a flushing actor thread) so the two budgets can move independently.
const DRAIN_SUBAGENTS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// Cap on the sum of every delete wait (subagent drain and old-thread drain).
/// Mirrors [`CLOSE_TOTAL_BUDGET`] so the delete toast cannot outlast it.
const DELETE_TOTAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);
/// `cap`, shrunk to what remains under `deadline`.
fn stage_budget(deadline: tokio::time::Instant, cap: std::time::Duration) -> std::time::Duration {
    cap.min(deadline.saturating_duration_since(tokio::time::Instant::now()))
}
/// What a close did.
/// `Superseded`: a live session replaced the target and survived.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseOutcome {
    Closed,
    NotResident,
    Superseded,
}
impl CloseOutcome {
    /// The spelling clients see in the close response.
    pub(crate) fn wire_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::NotResident => "notResident",
            Self::Superseded => "superseded",
        }
    }
}
impl MvpAgent {
    /// Ask a live session actor to shut down.
    pub(crate) fn request_session_shutdown(&self, id: &acp::SessionId) {
        if let Some(handle) = self.resident_handle(id) {
            let _ = handle
                .cmd_tx
                .send(SessionCommand::Shutdown(ShutdownKind::Graceful));
        }
    }
    /// ACP `session/close` and its pre-ACP spelling.
    /// Close waits its turn behind prompt intake; every wait spends from [`CLOSE_TOTAL_BUDGET`].
    pub(crate) async fn close_active_session(&self, id: &acp::SessionId) -> CloseOutcome {
        let deadline = tokio::time::Instant::now() + CLOSE_TOTAL_BUDGET;
        self.wait_for_load_to_settle(id, stage_budget(deadline, CLOSE_ATTACH_SETTLE_WAIT))
            .await;
        let Some(target) = self.resident_handle(id).map(|h| h.cmd_tx.clone()) else {
            return CloseOutcome::NotResident;
        };
        let intake = self.dispatch_lock(id);
        let intake_guard =
            tokio::time::timeout(stage_budget(deadline, CLOSE_INTAKE_WAIT), intake.lock())
                .await
                .ok();
        match self.resident_handle(id).map(|h| h.cmd_tx.clone()) {
            None => return CloseOutcome::NotResident,
            Some(current) if !current.same_channel(&target) => {
                return CloseOutcome::Superseded;
            }
            Some(_) => {}
        }
        if let Some(handle) = self.resident_handle(id) {
            handle.persist_resume_status().await;
        }
        if !self.hard_stop_resident(id, CancelTrigger::SessionClose) {
            return CloseOutcome::NotResident;
        }
        drop(intake_guard);
        self.remove_session_terminal(id, SessionLiveState::Completed);
        self.drain_old_session_thread_within(id, stage_budget(deadline, DRAIN_OLD_THREAD_WAIT))
            .await;
        self.finalize_session_replica(id);
        CloseOutcome::Closed
    }
    /// Cancel the running turn and shut the actor down; `false` when not resident.
    /// Close finalizes the replica afterward, delete must not.
    fn hard_stop_resident(&self, id: &acp::SessionId, trigger: CancelTrigger) -> bool {
        let Some(handle) = self.resident_handle(id) else {
            return false;
        };
        let _ = handle.cmd_tx.send(SessionCommand::Cancel(CancelOptions {
            cancel_subagents: true,
            kill_background_tasks: true,
            trigger: Some(trigger),
            ..Default::default()
        }));
        let _ = handle
            .cmd_tx
            .send(SessionCommand::Shutdown(ShutdownKind::CancelRunningTurn));
        true
    }
    /// Hard-stop before wiping history so delete cannot race live writers. Order matches [`Self::close_active_session`]: drop residency before any await.
    /// The supervisor treats a finished still-resident actor as a crash, so awaiting the subagent drain while resident races that sweep.
    /// Every wait spends from a shared [`DELETE_TOTAL_BUDGET`] so the two drains cannot stack into a toast twice as long as close's.
    pub(crate) async fn teardown_live_session_before_delete(&self, id: &acp::SessionId) {
        let deadline = tokio::time::Instant::now() + DELETE_TOTAL_BUDGET;
        let resident = self.hard_stop_resident(id, CancelTrigger::SessionDelete);
        if resident {
            self.remove_session_terminal(id, SessionLiveState::Completed);
        }
        distill_tools::implementations::distill::task::backend::ChannelBackend::new(
            self.subagent_event_tx.event_sender().0,
        )
        .teardown_session_and_drain(&id.0, stage_budget(deadline, DRAIN_SUBAGENTS_WAIT))
        .await;
        if resident {
            self.drain_old_session_thread_within(id, stage_budget(deadline, DRAIN_OLD_THREAD_WAIT))
                .await;
        }
    }
    /// Move the replica from `active` to `completed`.
    /// A hosting signal, not a conversation ending: only an explicit close sends it.
    pub(super) fn finalize_session_replica(&self, id: &acp::SessionId) {
        #[cfg(test)]
        self.finalize_spy.borrow_mut().push(id.0.to_string());
        if let Some(client) = self.session_registry_client() {
            let sid = id.0.to_string();
            tokio::spawn(async move {
                if let Err(e) = client.finalize(&sid).await {
                    tracing::warn!(error = %e, "session registry finalize failed (non-fatal)");
                }
            });
        }
    }
    /// Clone of the hosted handle, if any.
    /// Callers must not hold a registry borrow across an await: clone the handle out first.
    pub(crate) fn resident_handle(&self, id: &acp::SessionId) -> Option<SessionHandle> {
        self.session_registry.resident_handle(id)
    }
    pub(crate) fn is_resident(&self, id: &acp::SessionId) -> bool {
        self.session_registry.is_resident(id)
    }
    /// Register or replace the hosted handle. Returns the displaced handle.
    #[cfg(test)]
    pub(crate) fn insert_resident(
        &self,
        id: &acp::SessionId,
        handle: SessionHandle,
    ) -> Option<SessionHandle> {
        self.session_registry.put_resident(id, handle, None)
    }
    pub(super) fn install_resident(
        &self,
        id: &acp::SessionId,
        handle: SessionHandle,
        identity: Option<super::agent_directory::PendingRootIdentity>,
    ) -> Option<SessionHandle> {
        self.session_registry.put_resident(id, handle, identity)
    }
    pub(crate) fn resident_count(&self) -> usize {
        self.session_registry.resident_count()
    }
    pub(crate) fn resident_ids(&self) -> Vec<acp::SessionId> {
        self.session_registry.resident_ids()
    }
    pub(crate) fn with_resident_mut<R>(
        &self,
        id: &acp::SessionId,
        f: impl FnOnce(&mut SessionHandle) -> R,
    ) -> Option<R> {
        self.session_registry.with_resident_mut(id, f)
    }
    pub(crate) fn resident_cmd_txs(
        &self,
    ) -> Vec<tokio::sync::mpsc::UnboundedSender<SessionCommand>> {
        let mut txs = Vec::new();
        self.session_registry
            .for_each_resident(|_, handle| txs.push(handle.cmd_tx.clone()));
        txs
    }
    pub(crate) fn for_each_resident(&self, f: impl FnMut(&acp::SessionId, &SessionHandle)) {
        self.session_registry.for_each_resident(f)
    }
    /// Every handle leaving residency passes through here: it SIGKILLs the child-process tree before the actor drains `Shutdown`.
    /// That runs even on idle-unload, so a wedged session's tree is still reclaimed.
    pub(super) fn take_session(&self, id: &acp::SessionId) -> Option<SessionHandle> {
        let handle = self.session_registry.take_resident(id);
        if let Some(handle) = &handle
            && let Some(scope) = &handle.tool_context.process_scope
        {
            scope.kill_all();
        }
        handle
    }
    /// Remove a session without finalizing; it stays resumable on disk.
    pub(crate) fn remove_session(&self, id: &acp::SessionId) {
        self.retire_root_session(id);
        let _ = self
            .subagent_event_tx
            .send(distill_tools::implementations::distill::task::types::SubagentEvent::TeardownSession {
                parent_session_id: id.0.to_string(),
                respond_to: None,
            });
        self.take_session(id);
        self.resident_roster_titles
            .borrow_mut()
            .remove(id.0.as_ref());
        self.session_registry.remove_retired_root(id);
        self.session_registry.release(id);
        self.end_local_workspace_session(id, WorkspaceBindingOwner::Session);
        self.log_resource_usage(distill_telemetry::events::ResourceReportTrigger::SessionClose);
    }
    /// Release the workspace binding an install took; a resumed session re-binds at install.
    /// A successor install may have re-bound the id since, so an install's release is the
    /// workspace's compare-and-unmap against the toolset bound for that install.
    fn end_local_workspace_session(&self, id: &acp::SessionId, owner: WorkspaceBindingOwner) {
        let ops = self.workspace_ops.borrow();
        let Some(ops) = ops.as_ref() else {
            return;
        };
        match owner {
            WorkspaceBindingOwner::Session => ops.end_local_session(id.0.as_ref()),
            WorkspaceBindingOwner::Install(Some(bound)) => {
                if !ops.end_local_session_if_bound(id.0.as_ref(), &bound) {
                    tracing::debug!(
                        session_id = %id.0,
                        "install rollback: binding no longer held by this install; nothing released"
                    );
                }
            }
            WorkspaceBindingOwner::Install(None) => {}
        }
    }
    /// Bind an accepted install's toolset to its workspace session and, for an attach, record the
    /// binding on the install so [`Self::roll_back_install`] releases exactly that. One synchronous
    /// step, so the record can never lag the bind.
    pub(super) fn bind_accepted_install(
        &self,
        workspace_ops: &distill_workspace::WorkspaceOps,
        id: &acp::SessionId,
        cwd: &std::path::Path,
        hunk_tracker: &distill_hunk_tracker::HunkTrackerHandle,
        toolset: &Arc<FinalizedToolset>,
        install_id: Option<u64>,
    ) {
        let bound =
            crate::session::bind_installed_toolset(workspace_ops, id, cwd, hunk_tracker, toolset);
        if let (Some(install_id), Some(bound)) = (install_id, bound) {
            self.session_registry
                .record_bound_toolset(id, install_id, bound);
        }
    }
    /// Take a refused or withdrawn install back: shut its actor down, then release the binding taken
    /// for it, owner-checked so a successor's binding under the same id survives. A refused install
    /// was never bound, so it releases nothing.
    pub(super) async fn roll_back_install(&self, id: &acp::SessionId, withdrawn: WithdrawnInstall) {
        let WithdrawnInstall {
            handle,
            thread,
            bound_toolset,
        } = withdrawn;
        self.discard_failed_install(handle, thread).await;
        #[cfg(test)]
        super::test_hooks::pause_at(super::test_hooks::AttachPause::BeforeRelease).await;
        self.end_local_workspace_session(id, WorkspaceBindingOwner::Install(bound_toolset));
    }
    /// [`Self::roll_back_install`] from a `Drop`, which cannot drain: a still-running actor thread
    /// goes back on the entry so the sweep reaps it (settlement retires it if a restored presence
    /// already carries one).
    pub(super) fn roll_back_install_sync(&self, id: &acp::SessionId, withdrawn: WithdrawnInstall) {
        let WithdrawnInstall {
            handle,
            thread,
            bound_toolset,
        } = withdrawn;
        self.shutdown_install(handle);
        if let Some(thread) = thread.filter(|thread| !thread.is_finished()) {
            self.session_registry.set_thread(id, thread);
        }
        self.end_local_workspace_session(id, WorkspaceBindingOwner::Install(bound_toolset));
    }
    /// Shut down an actor whose install was taken back and reap its child processes.
    fn shutdown_install(&self, installed: SessionHandle) {
        if let Some(scope) = &installed.tool_context.process_scope {
            scope.kill_all();
        }
        let _ = installed
            .cmd_tx
            .send(SessionCommand::Shutdown(ShutdownKind::Graceful));
    }
    /// [`Self::shutdown_install`], then wait out the actor thread within the drain budget.
    async fn discard_failed_install(
        &self,
        installed: SessionHandle,
        thread: Option<SessionThread>,
    ) {
        self.shutdown_install(installed);
        let deadline = std::time::Instant::now() + DRAIN_OLD_THREAD_WAIT;
        while thread.as_ref().is_some_and(|thread| !thread.is_finished())
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    /// Per-session prompt-intake lock: prompts land in submission order and a cancel cannot overtake the prompt it targets.
    /// Keep the work done while holding it short.
    pub(super) fn dispatch_lock(&self, id: &acp::SessionId) -> std::rc::Rc<tokio::sync::Mutex<()>> {
        self.session_registry.dispatch_lock(id)
    }
    /// Per-session lock serializing model and reasoning-effort changes; see `handlers::model_switch`.
    pub(crate) fn config_mutation_lock(
        &self,
        id: &acp::SessionId,
    ) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.session_registry.config_mutation_lock(id)
    }
    /// Record the coarse lifecycle state for a session.
    pub(super) fn set_session_live_state(&self, id: &acp::SessionId, state: SessionLiveState) {
        self.session_registry.set_live(id, state);
    }
    /// Read the recorded lifecycle state for a session (test observability).
    #[cfg(test)]
    pub(super) fn session_live_state_for(&self, id: &acp::SessionId) -> Option<SessionLiveState> {
        self.session_registry.live(id)
    }
    /// Broadcast the removal delta; the spy records it because the live-state entry is dropped with the session.
    pub(super) fn record_roster_delta(&self, id: &acp::SessionId, final_state: SessionLiveState) {
        #[cfg(test)]
        self.roster_delta_spy
            .borrow_mut()
            .push((id.0.to_string(), final_state));
        tracing::debug!(
            session_id = %id.0,
            ?final_state,
            "roster delta: session removed"
        );
        self.emit_roster_changed(Vec::new(), vec![id.0.to_string()]);
    }
    /// Broadcast the upsert delta for a resident session.
    pub(crate) fn push_roster_delta_upserted(&self, id: &acp::SessionId) {
        if let Some(entry) = self.resident_roster_entry(id) {
            self.emit_roster_changed(vec![entry], Vec::new());
        }
    }
    /// Upsert with a caller-supplied activity: at turn-start the actor has not published `current_prompt_id` yet, so a natural read would say Idle.
    pub(super) fn push_roster_activity_delta(
        &self,
        id: &acp::SessionId,
        activity: crate::agent::roster::RosterActivity,
    ) {
        if let Some(mut entry) = self.resident_roster_entry(id) {
            entry.activity = activity;
            self.emit_roster_changed(vec![entry], Vec::new());
        }
    }
    /// Roster-wide notification (no `sessionId`): the leader broadcasts it to every client instead of routing by session.
    pub(super) fn emit_roster_changed(
        &self,
        upserted: Vec<crate::agent::roster::RosterEntry>,
        removed: Vec<String>,
    ) {
        if upserted.is_empty() && removed.is_empty() {
            return;
        }
        let payload = crate::agent::roster::RosterChanged { upserted, removed };
        if let Ok(params) = serde_json::value::to_raw_value(&payload) {
            self.gateway
                .forward_fire_and_forget(acp::ExtNotification::new(
                    crate::agent::roster::SESSIONS_CHANGED_METHOD,
                    params.into(),
                ));
        }
    }
    /// Dashboard activity.
    /// Precedence: NeedsInput (even mid-turn), then Working, then the coarse `SessionLiveState`.
    pub(super) fn resident_activity(
        &self,
        id: &acp::SessionId,
    ) -> crate::agent::roster::RosterActivity {
        use crate::agent::roster::RosterActivity;
        let (needs_input, turn_running) = self
            .resident_handle(id)
            .map(|h| {
                let needs_input = h
                    .pending_interactions
                    .lock()
                    .map(|g| !g.is_empty())
                    .unwrap_or(false);
                let turn_running = h
                    .current_prompt_id
                    .lock()
                    .map(|g| g.is_some())
                    .unwrap_or(false);
                (needs_input, turn_running)
            })
            .unwrap_or((false, false));
        if needs_input {
            return RosterActivity::NeedsInput;
        }
        if turn_running {
            return RosterActivity::Working;
        }
        match self.session_registry.live(id) {
            Some(SessionLiveState::Completed) => RosterActivity::Completed,
            Some(SessionLiveState::DeadFailed) => RosterActivity::Dead,
            Some(SessionLiveState::Dormant) => RosterActivity::Dormant,
            Some(SessionLiveState::Attaching | SessionLiveState::Working) => RosterActivity::Idle,
            Some(SessionLiveState::IdleResident) | None => RosterActivity::Idle,
        }
    }
    /// Roster entry for a resident session; `None` when not resident.
    pub(super) fn resident_roster_entry(
        &self,
        id: &acp::SessionId,
    ) -> Option<crate::agent::roster::RosterEntry> {
        if self.session_registry.is_headless(id) {
            return None;
        }
        let session_id = id.0.to_string();
        let (cwd, is_worktree, model_id, reasoning_effort, yolo) = {
            let h = self.resident_handle(id)?;
            (
                h.display_cwd.clone().unwrap_or_else(|| h.info.cwd.clone()),
                h.display_cwd.is_some(),
                Some(h.model_id.0.to_string()),
                h.reasoning_effort,
                h.yolo_mode,
            )
        };
        let (title, last_turn_summary) = self
            .resident_roster_titles
            .borrow()
            .get(&session_id)
            .cloned()
            .unwrap_or_default();
        Some(crate::agent::roster::RosterEntry {
            title,
            last_turn_summary,
            session_id,
            cwd,
            is_worktree,
            session_kind: None,
            model_id,
            reasoning_effort,
            yolo,
            activity: self.resident_activity(id),
            resident: true,
            last_change_unix_ms: chrono::Utc::now().timestamp_millis(),
            origin: crate::agent::roster::RosterOrigin::Local,
        })
    }
    /// Snapshot all resident sessions as roster entries (synchronous; no disk).
    pub(super) fn resident_roster_entries(&self) -> Vec<crate::agent::roster::RosterEntry> {
        let ids: Vec<acp::SessionId> = self.resident_ids();
        ids.iter()
            .filter_map(|id| self.resident_roster_entry(id))
            .collect()
    }
    /// Full roster: resident actors plus recent on-disk sessions; resident wins an id collision.
    pub(crate) async fn build_roster(&self) -> Vec<crate::agent::roster::RosterEntry> {
        let resident = self.resident_roster_entries();
        let summaries = crate::session::persistence::list_recent_summaries(200)
            .await
            .unwrap_or_default();
        let entries = crate::agent::roster::merge_roster(resident, summaries);
        self.cache_resident_titles(&entries);
        entries
    }
    /// Refresh `resident_roster_titles` from the freshly-built roster.
    pub(super) fn cache_resident_titles(&self, entries: &[crate::agent::roster::RosterEntry]) {
        *self.resident_roster_titles.borrow_mut() = entries
            .iter()
            .filter(|e| e.resident)
            .map(|e| {
                (
                    e.session_id.clone(),
                    (e.title.clone(), e.last_turn_summary.clone()),
                )
            })
            .collect();
    }
    /// Emit the final roster delta, then drop the session from all maps.
    pub(super) fn remove_session_terminal(
        &self,
        id: &acp::SessionId,
        final_state: SessionLiveState,
    ) {
        self.record_roster_delta(id, final_state);
        self.remove_session(id);
    }
    /// Reap a resident actor that exited unexpectedly; the conversation stays resumable on disk.
    pub(super) fn reap_dead_session(&self, id: &acp::SessionId) {
        self.remove_session_terminal(id, SessionLiveState::DeadFailed);
    }
    /// Reap finished actor threads.
    /// Resident and finished is a crash (`DeadFailed`); non-resident and finished is the expected clean exit, dropped without demotion.
    /// `is_finished()` alone cannot tell them apart, which is why residency decides.
    pub(super) fn sweep_dead_sessions(&self) {
        self.session_registry.reap_retired_threads();
        let dead = self.session_registry.finished_threads();
        for id in dead {
            if self.session_registry.live(&id) == Some(SessionLiveState::Attaching)
                && !self.is_resident(&id)
            {
                continue;
            }
            if self.is_resident(&id) {
                tracing::warn!(
                    session_id = %id.0,
                    "Resident session actor exited unexpectedly; reaping as DeadFailed"
                );
                self.reap_dead_session(&id);
            } else {
                self.session_registry.clear_exited_thread(&id);
                tracing::debug!(
                    session_id = %id.0,
                    "Reaped finished thread for non-resident session (clean exit)"
                );
            }
        }
    }
    /// Idempotent join-handle supervisor: sweeps when a session thread reports its exit, so an idle agent stays asleep.
    /// Sweeps under `catch_unwind` so one bad sweep cannot end supervision.
    /// The `LocalRef` to `self` is sound because the agent owns and outlives the `LocalSet`.
    pub(super) fn ensure_session_supervisor(&self) {
        if self.supervisor_started.replace(true) {
            return;
        }
        #[cfg(test)]
        self.supervisor_spawn_count
            .set(self.supervisor_spawn_count.get() + 1);
        let agent_ref = LocalRef::new(self);
        let mut exits = crate::session::SessionThread::exits();
        tokio::task::spawn_local(async move {
            loop {
                tokio::time::sleep(SESSION_SUPERVISOR_TICK).await;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    agent_ref.get().sweep_dead_sessions();
                }));
                if result.is_err() {
                    tracing::error!("session supervisor sweep panicked; continuing supervision");
                }
                let _ = tokio::time::timeout(SESSION_SUPERVISOR_FALLBACK, exits.changed()).await;
            }
        });
    }
    pub(super) async fn session_is_busy(&self, id: &acp::SessionId) -> bool {
        let Some(handle) = self.resident_handle(id) else {
            return false;
        };
        let turn_running = handle
            .current_prompt_id
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(true);
        if turn_running {
            return true;
        }
        if crate::session::pending_interaction::has_parked_plan_approval(
            &handle.pending_interactions,
        ) {
            return true;
        }
        tokio::time::timeout(IDLE_QUERY_TIMEOUT, handle.is_busy())
            .await
            .unwrap_or(true)
    }
    /// Counts for `x.ai/debug/agent`, including maps outside the registry.
    pub(crate) async fn registry_snapshot(&self) -> RegistrySnapshot {
        let subagents =
            distill_tools::implementations::distill::task::backend::ChannelBackend::new(
                self.subagent_event_tx.event_sender().0,
            )
            .registry_counts()
            .await;
        let workspace_ops = self.workspace_ops.borrow();
        let workspace = workspace_ops
            .as_ref()
            .and_then(|ops| ops.workspace_handle());
        let counts = self.session_registry.counts();
        RegistrySnapshot {
            sessions: self.resident_count(),
            loading_sessions: self.session_registry.attaching_count(),
            session_registry_entries: counts.entries,
            session_threads: counts.session_threads,
            resident_resources: counts.resident_resources,
            retained_resources: counts.retained_resources,
            dispatch_locks: counts.dispatch_locks,
            live_orphan_heal_locks: counts.live_orphan_heal_locks,
            config_mutation_locks: counts.config_mutation_locks,
            session_turn_numbers: counts.session_turn_numbers,
            permission_event_receivers: counts.permission_event_receivers,
            model_unavailable_sessions: counts.model_unavailable_sessions,
            session_live_state: counts.session_live_state,
            session_index_claims: counts.session_index_claims,
            require_gateway_sessions: counts.require_gateway_sessions,
            subagent_pending: subagents.pending,
            subagent_active: subagents.active,
            subagent_completed: subagents.completed,
            subagent_queued: subagents.queued,
            workspace_bindings: workspace.map(|h| h.session_count()),
            workspace_activity_sessions: workspace.map(|h| h.activity_tracker().session_count()),
        }
    }
}
/// Field names are the wire contract of `x.ai/debug/agent`'s `registries` object; each maps to the same-named registry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct RegistrySnapshot {
    pub sessions: usize,
    pub loading_sessions: usize,
    /// Ids the session registry still tracks.
    /// Non-zero when every count below is zero means an entry survived with a field none of them name.
    pub session_registry_entries: usize,
    pub session_threads: usize,
    pub resident_resources: usize,
    pub retained_resources: usize,
    pub dispatch_locks: usize,
    pub live_orphan_heal_locks: usize,
    pub config_mutation_locks: usize,
    pub session_turn_numbers: usize,
    pub permission_event_receivers: usize,
    pub model_unavailable_sessions: usize,
    pub session_live_state: usize,
    pub session_index_claims: usize,
    pub require_gateway_sessions: usize,
    pub subagent_pending: usize,
    pub subagent_active: usize,
    pub subagent_completed: usize,
    /// Spawns parked at the session concurrent limit.
    pub subagent_queued: usize,
    pub workspace_bindings: Option<usize>,
    pub workspace_activity_sessions: Option<usize>,
}
