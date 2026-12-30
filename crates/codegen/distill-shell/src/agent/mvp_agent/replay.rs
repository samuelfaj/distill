// Modified for Distill by Samuel Fajreldines, 2026.
//! Forwards recorded session updates back to a loading client, fitting completion records written before the size limit existed.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;

use agent_client_protocol as acp;
use tracing::Instrument as _;
use distill_paths::AbsPathBuf;

use super::{MvpAgent, mark_as_replay, stamp_meta_value};
use crate::session::storage::{ReplayToolCollapser, UnfinishedSubagent};

/// Max in-flight `forward_with_completion` receivers during cold resume.
/// Unbounded enqueue with sync pager apply peaks the pager at multi-GB on huge sessions; this keeps ACP apply roughly windowed.
pub(super) const REPLAY_COMPLETION_WINDOW: usize = 64;

type ReplayCompletionRx = tokio::sync::oneshot::Receiver<distill_acp_lib::AcpResult<()>>;

/// A client that takes this long over one window of lines is not reading; waiting longer would hang its `session/load`.
const WRITE_STALL: std::time::Duration = std::time::Duration::from_secs(5);

/// Sliding window of replay completion receivers.
/// Awaits the oldest when full so at most [`REPLAY_COMPLETION_WINDOW`] notifications sit un-acked.
pub(super) struct ReplayCompletionDrain {
    pending: VecDeque<ReplayCompletionRx>,
    forwarded: usize,
    window: Option<SharedWindow>,
}

/// Over a byte stream a notification completes when it is queued, so there the window is kept against the lines written.
/// The count does not tell whose line was written, so the replays running on one connection share one window.
pub(super) struct WrittenLines {
    lines: tokio::sync::watch::Receiver<u64>,
    replays: Cell<usize>,
    /// Lines written when the first of the running replays began.
    base: Cell<u64>,
    /// Lines the running replays have queued since.
    queued: Cell<u64>,
}

impl WrittenLines {
    pub(super) fn new(lines: tokio::sync::watch::Receiver<u64>) -> Self {
        Self {
            lines,
            replays: Cell::new(0),
            base: Cell::new(0),
            queued: Cell::new(0),
        }
    }
}

/// One replay's share of the window.
struct SharedWindow(Rc<WrittenLines>);

impl SharedWindow {
    fn join(written: Rc<WrittenLines>) -> Self {
        if written.replays.get() == 0 {
            written.base.set(*written.lines.borrow());
            written.queued.set(0);
        }
        written.replays.set(written.replays.get() + 1);
        Self(written)
    }

    /// Counts one more queued line and waits until the client has read enough for it. `false` when it stopped reading.
    async fn queue_line(&self) -> bool {
        let written = &self.0;
        written.queued.set(written.queued.get() + 1);
        let window = REPLAY_COMPLETION_WINDOW as u64;
        let target = written.base.get() + written.queued.get().saturating_sub(window);
        let mut lines = written.lines.clone();
        let caught_up = lines.wait_for(|lines| *lines >= target);
        matches!(
            tokio::time::timeout(WRITE_STALL, caught_up).await,
            Ok(Ok(_))
        )
    }
}

impl Drop for SharedWindow {
    fn drop(&mut self) {
        self.0.replays.set(self.0.replays.get() - 1);
    }
}

impl ReplayCompletionDrain {
    pub(super) fn new(written: Option<Rc<WrittenLines>>) -> Self {
        Self {
            pending: VecDeque::with_capacity(REPLAY_COMPLETION_WINDOW),
            forwarded: 0,
            window: written.map(SharedWindow::join),
        }
    }

    pub(super) async fn push(&mut self, rx: ReplayCompletionRx) {
        if self.pending.len() >= REPLAY_COMPLETION_WINDOW
            && let Some(oldest) = self.pending.pop_front()
        {
            let _ = oldest.await;
        }
        self.pending.push_back(rx);
        self.forwarded += 1;
        if let Some(window) = &self.window
            && !window.queue_line().await
        {
            tracing::warn!("replay: the client stopped reading; sending the rest without waiting");
            self.window = None;
        }
    }

    pub(super) fn forwarded(&self) -> usize {
        self.forwarded
    }

    pub(super) async fn drain_all(mut self) {
        while let Some(rx) = self.pending.pop_front() {
            let _ = rx.await;
        }
    }
}

impl MvpAgent {
    /// Records written before completions were bounded can still be too long for a client to read.
    /// `None` drops one that cannot be shrunk, which costs a completion event but keeps the connection.
    fn fitted_replay_params(
        params: Box<serde_json::value::RawValue>,
    ) -> Option<Box<serde_json::value::RawValue>> {
        use crate::tools::task_completed_frame::{Refit, refit_recorded};

        match refit_recorded(&params) {
            Refit::Unchanged => Some(params),
            Refit::Fitted(fitted) => Some(fitted.into_inner()),
            Refit::Unfittable => {
                tracing::warn!(
                    bytes = params.get().len(),
                    "replay: dropping a completion too long to send"
                );
                None
            }
        }
    }

    /// Forward one raw JSONL replay line. Dispatches by on-disk method name: ACP updates (`"session/update"`) become a typed `SessionNotification` for correct TUI dispatch.
    /// Direct dispatch preserves Rust types, not method strings. Grok updates (`"_x.ai/session/update"`) become an `ExtNotification`.
    /// When `mark_replay` is true, the notification is tagged with `_meta.isReplay: true` so the client knows it's historical data. Cursor-based reconnects set this to false for events after the cursor so the client processes them as live updates.
    pub(super) fn forward_raw_replay_line(
        &self,
        line: &str,
        persist_data: Option<&serde_json::Value>,
        target_client_id: Option<&serde_json::Value>,
        mark_replay: bool,
        collapser: &mut ReplayToolCollapser,
    ) -> Option<ReplayCompletionRx> {
        use crate::session::storage::RawLinePeek;

        let env = match serde_json::from_str::<RawLinePeek<'_>>(line) {
            Ok(e) => e,
            Err(e) => {
                tracing::debug!(?e, "replay: skipping unparseable JSONL line");
                return None;
            }
        };
        // updates.jsonl only persists `_x.ai/session/update` and `session/update`.
        // Unknown methods fall through to the ACP parse below and are dropped on error.
        let method = env.method.unwrap_or("session/update");
        let Some(raw_params) = env.params else {
            tracing::debug!("replay: skipping JSONL line with no params");
            return None;
        };
        let is_xai = method == "_x.ai/session/update";

        if is_xai {
            // The fast-path forwards raw params with no `_meta` round-trip, so it can stamp nothing
            // When a `target_client_id` is present we MUST take the injection path instead
            // Otherwise the replay would lose the target and the leader would broadcast it to every subscriber
            if target_client_id.is_none() && !mark_replay {
                if let Ok(owned) =
                    serde_json::value::RawValue::from_string(raw_params.get().to_owned())
                    && let Some(owned) = Self::fitted_replay_params(owned)
                {
                    return Some(
                        self.gateway
                            .forward_with_completion(acp::ExtNotification::new(
                                "x.ai/session/update",
                                std::sync::Arc::from(owned),
                            )),
                    );
                }
                return None;
            }
            let Ok(mut params) = serde_json::from_str::<serde_json::Value>(raw_params.get()) else {
                tracing::debug!("replay: skipping xAI update with unparseable params");
                return None;
            };
            if let Some(obj) = params.as_object_mut() {
                let meta = obj.entry("_meta").or_insert_with(|| serde_json::json!({}));
                if let Some(m) = meta.as_object_mut() {
                    // `isReplay` only applies to historical replay events, not the post-cursor live deltas that reach this path when a target is set
                    if mark_replay {
                        m.insert("isReplay".to_string(), serde_json::json!(true));
                    }
                    if let Some(pd) = persist_data {
                        m.insert("x.ai/persist".to_string(), pd.clone());
                    }
                    if let Some(tid) = target_client_id {
                        m.insert("x.ai/leaderClientId".to_string(), tid.clone());
                    }
                }
            }
            if let Ok(raw_val) = serde_json::value::to_raw_value(&params)
                && let Some(raw_val) = Self::fitted_replay_params(raw_val)
            {
                return Some(
                    self.gateway
                        .forward_with_completion(acp::ExtNotification::new(
                            "x.ai/session/update",
                            std::sync::Arc::from(raw_val),
                        )),
                );
            }
            return None;
        }

        let Ok(notification) = serde_json::from_str::<acp::SessionNotification>(raw_params.get())
        else {
            tracing::debug!("replay: skipping ACP update with unparseable params");
            return None;
        };
        let acp::SessionNotification {
            session_id,
            mut update,
            meta,
            ..
        } = notification;
        crate::session::storage::tool_result::restore_content(&mut update);
        let update = collapser.push(update)?;
        let mut notification = acp::SessionNotification::new(session_id, update);
        notification.meta = meta;
        if mark_replay {
            mark_as_replay(&mut notification.meta, persist_data);
        }
        // Stamp the leader unicast target regardless of mark_replay
        // The leader then routes both historical and post-cursor live deltas only to the loading client
        if let Some(tid) = target_client_id {
            stamp_meta_value(&mut notification.meta, "x.ai/leaderClientId", tid);
        }
        Some(self.gateway.forward_with_completion(notification))
    }

    /// Replay updates from disk and drain completions.
    /// Returns `(initial_total_tokens, end_offset, unfinished_subagents)`.
    pub(super) async fn replay_session_updates(
        &self,
        session_id: &acp::SessionId,
        cwd: &AbsPathBuf,
        updates_file_path: &Option<PathBuf>,
        persist_data: Option<&serde_json::Value>,
        target_client_id: Option<&serde_json::Value>,
        cursor: Option<&str>,
        skip_local_background_tasks: bool,
    ) -> Result<(u64, u64, Vec<UnfinishedSubagent>), acp::Error> {
        let mut replay_timer = crate::instrumentation_timer!("session.load_session_replay");
        replay_timer.with_field("session_id", session_id.0.as_ref());
        replay_timer.with_field("cwd", cwd.as_str());
        replay_timer.with_subphase(distill_telemetry::startup::Subphase::SessionReplay);
        let subphase = replay_timer.subphase_span();
        let active = subphase.is_some();
        let replay_parent = subphase.unwrap_or_else(tracing::Span::current);
        macro_rules! replay_step_timer {
            ($startup:literal, $neutral:literal) => {
                if active {
                    crate::instrumentation_timer!($startup)
                } else {
                    crate::instrumentation_timer!($neutral)
                }
            };
        }
        macro_rules! replay_step_span {
            ($startup:literal, $neutral:literal $(, $field:ident = $value:expr)?) => {
                if active {
                    tracing::info_span!(parent: &replay_parent, $startup $(, $field = $value)?)
                } else {
                    tracing::info_span!(parent: &replay_parent, $neutral $(, $field = $value)?)
                }
            };
        }

        let Some(updates_path) = updates_file_path.as_ref() else {
            tracing::warn!(session_id = %session_id.0, "replay: no updates file path");
            return Ok((0, 0, Vec::new()));
        };

        let file_size = std::fs::metadata(updates_path)
            .map(|m| m.len())
            .unwrap_or(0);

        // Inline blocking I/O: spawn_blocking has multi-second latency on LocalSet.
        let Ok(transcript) = std::fs::File::open(updates_path) else {
            return Ok((0, 0, Vec::new()));
        };
        let plan = {
            let _timer = replay_step_timer!(
                "startup.session_replay.read_and_filter",
                "session.replay.read_and_filter"
            );
            let _span = replay_step_span!(
                "startup.session_replay.read_and_filter",
                "session.replay.read_and_filter",
                bytes = file_size
            )
            .entered();
            let reader = std::io::BufReader::new(&transcript);
            crate::session::storage::plan_replay(reader, cursor)
        };
        let plan = match plan {
            Ok(plan) if plan.end_offset > 0 => plan,
            Ok(_) => return Ok((0, 0, Vec::new())),
            Err(error) => {
                tracing::warn!(session_id = %session_id.0, %error, "replay: transcript is unreadable");
                return Ok((0, 0, Vec::new()));
            }
        };
        let end_offset = plan.end_offset;
        let unfinished_subagents = plan.unfinished_subagents;

        if cursor.is_some() {
            let sending = plan.lines.len();
            if plan.mark_replay {
                tracing::warn!(
                    session_id = %session_id.0,
                    "replay: cursor not found, falling back to full replay"
                );
            } else {
                tracing::info!(
                    session_id = %session_id.0,
                    skipped = plan.total_live - sending,
                    remaining = sending,
                    "replay: cursor found, skipping events"
                );
            }
        }

        let last_tokens = plan.last_tokens;
        let mark_replay = plan.mark_replay;

        if let Some(max_seq) = plan.max_event_seq {
            crate::util::event_id::ensure_event_counter_at_least(max_seq + 1);
        }

        let updates_count = plan.lines.len() as u64;
        let mut drain = ReplayCompletionDrain::new(self.written_lines.clone());

        {
            let _timer = replay_step_timer!(
                "startup.session_replay.forward_updates",
                "session.replay.forward_updates"
            );
            let forward_span = replay_step_span!(
                "startup.session_replay.forward_updates",
                "session.replay.forward_updates",
                updates = updates_count
            );
            async {
                let mut collapser = ReplayToolCollapser::new();
                let mut reader = crate::session::storage::SpanReader::new(&transcript)?;
                for span in plan.lines {
                    let line = reader.read(span)?;
                    if skip_local_background_tasks && line_is_background_tasks_update(line) {
                        continue;
                    }
                    if let Some(rx) = self.forward_raw_replay_line(
                        line,
                        persist_data,
                        target_client_id,
                        mark_replay,
                        &mut collapser,
                    ) {
                        drain.push(rx).await;
                    }
                }
                Ok::<(), std::io::Error>(())
            }
            .instrument(forward_span)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(session_id = %session_id.0, %error, "replay: transcript changed while it was read");
            });
        }

        if updates_count > 0 && drain.forwarded() == 0 {
            tracing::warn!(
                updates_count,
                "Replay sent updates but collected 0 completions — \
                 forward_raw_replay_line must use gateway.forward_with_completion(). \
                 See: session/load notification ordering bug."
            );
        }
        {
            let _timer = replay_step_timer!(
                "startup.session_replay.drain_completions",
                "session.replay.drain_completions"
            );
            let drain_span = replay_step_span!(
                "startup.session_replay.drain_completions",
                "session.replay.drain_completions"
            );
            drain.drain_all().instrument(drain_span).await;
        }

        tracing::info!(
            session_id = %session_id.0,
            updates_count,
            end_offset,
            file_size,
            "replay: completed"
        );

        replay_timer.with_field("updates_count", updates_count);

        Ok((last_tokens, end_offset, unfinished_subagents))
    }

    /// Enqueue replay notifications for updates appended after `from_offset`. Intentionally sync (not async) so no prompt task can make progress before the gate flips.
    /// The delta tail is typically small (appends during the just-finished replay). Windowing would require `.await` here and would delay the gate flip; the caller drains the returned receivers before `LoadSessionResponse`.
    /// When `mark_replay` is false (cursor-based reconnect), delta events are forwarded without `_meta.isReplay`. They are truly new events the client has not seen.
    pub(super) fn replay_session_updates_from_offset_enqueue(
        &self,
        session_id: &acp::SessionId,
        updates_file_path: &Option<PathBuf>,
        from_offset: u64,
        persist_data: Option<&serde_json::Value>,
        target_client_id: Option<&serde_json::Value>,
        mark_replay: bool,
        skip_local_background_tasks: bool,
    ) -> Vec<ReplayCompletionRx> {
        use std::io::{Read, Seek, SeekFrom};

        let Some(updates_path) = updates_file_path.as_ref() else {
            return Vec::new();
        };

        let mut file = match std::fs::File::open(updates_path) {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        if file.seek(SeekFrom::Start(from_offset)).is_err() {
            return Vec::new();
        }
        let mut contents = String::new();
        if file.read_to_string(&mut contents).is_err() || contents.is_empty() {
            return Vec::new();
        }

        let live_lines = crate::session::storage::filter_delta_replay_lines(&contents);
        let delta_count = live_lines.len();

        let mut completions = Vec::with_capacity(live_lines.len());
        let mut collapser = ReplayToolCollapser::new();
        for line in &live_lines {
            if skip_local_background_tasks && line_is_background_tasks_update(line) {
                continue;
            }
            if let Some(rx) = self.forward_raw_replay_line(
                line,
                persist_data,
                target_client_id,
                mark_replay,
                &mut collapser,
            ) {
                completions.push(rx);
            }
        }

        if delta_count > 0 && completions.is_empty() {
            tracing::warn!(
                delta_count,
                "Delta replay sent updates but collected 0 completions — \
                 forward_raw_replay_line must use gateway.forward_with_completion(). \
                 See: session/load notification ordering bug."
            );
        }

        if delta_count > 0 {
            tracing::info!(
                session_id = %session_id.0,
                delta_count,
                from_offset,
                "Delta replay enqueued updates (drain pending)"
            );
        }

        completions
    }
}

/// True when a persisted updates.jsonl line is a local `background_tasks` snapshot.
/// Gateway-backed attaches skip these so a stale empty list cannot last-wins-clear remote Running.
fn line_is_background_tasks_update(line: &str) -> bool {
    line.contains("\"sessionUpdate\":\"background_tasks\"")
}

#[cfg(test)]
mod drain_tests {
    use std::rc::Rc;

    use super::{REPLAY_COMPLETION_WINDOW, ReplayCompletionDrain, WrittenLines};

    #[tokio::test]
    async fn completion_window_drains_all_ready_receivers() {
        assert_eq!(REPLAY_COMPLETION_WINDOW, 64);
        let mut drain = ReplayCompletionDrain::new(None);
        for _ in 0..5 {
            let (tx, rx) = tokio::sync::oneshot::channel();
            tx.send(Ok(())).unwrap();
            drain.push(rx).await;
        }
        assert_eq!(drain.forwarded(), 5);
        drain.drain_all().await;
    }

    #[tokio::test]
    async fn completion_window_awaits_oldest_before_exceeding_cap() {
        let mut drain = ReplayCompletionDrain::new(None);
        let mut early_txs = Vec::new();
        for _ in 0..REPLAY_COMPLETION_WINDOW {
            let (tx, rx) = tokio::sync::oneshot::channel();
            early_txs.push(tx);
            drain.push(rx).await;
        }
        let (overflow_tx, overflow_rx) =
            tokio::sync::oneshot::channel::<distill_acp_lib::AcpResult<()>>();
        {
            let push = drain.push(overflow_rx);
            tokio::pin!(push);
            tokio::select! {
                _ = &mut push => panic!("push must wait for the oldest completion when the window is full"),
                _ = tokio::task::yield_now() => {}
            }
            early_txs
                .remove(0)
                .send(Ok(()))
                .expect("oldest receiver still live");
            push.await;
        }
        overflow_tx.send(Ok(())).ok();
        for tx in early_txs {
            let _ = tx.send(Ok(()));
        }
        drain.drain_all().await;
    }

    async fn push_queued(drain: &mut ReplayCompletionDrain, count: usize) {
        for _ in 0..count {
            let (tx, rx) = tokio::sync::oneshot::channel();
            tx.send(Ok(())).unwrap();
            drain.push(rx).await;
        }
    }

    /// Queued is not read: without this a whole transcript, 1.2 GB for a 210 MB one, waited in the queue for the client.
    #[tokio::test(start_paused = true)]
    async fn a_replay_stays_one_window_ahead_of_what_the_client_read() {
        // Lines the connection wrote before the replay do not count
        let (written, lines) = tokio::sync::watch::channel(10);
        let mut drain = ReplayCompletionDrain::new(Some(Rc::new(WrittenLines::new(lines))));
        push_queued(&mut drain, REPLAY_COMPLETION_WINDOW).await;
        {
            let mut next = std::pin::pin!(push_queued(&mut drain, 2));
            assert!(futures::poll!(next.as_mut()).is_pending());
            written.send_replace(11);
            assert!(futures::poll!(next.as_mut()).is_pending());
            written.send_replace(12);
            assert!(futures::poll!(next.as_mut()).is_ready());
        }

        // A client that reads nothing, or is gone, must not hang the load
        push_queued(&mut drain, 3).await;
        assert!(drain.window.is_none());
    }

    /// Counted separately, every written line would let each of them queue one more, and the queue would grow with the transcripts.
    #[tokio::test]
    async fn replays_on_one_connection_share_the_window() {
        let (written, lines) = tokio::sync::watch::channel(0);
        let connection = Rc::new(WrittenLines::new(lines));
        let mut first = ReplayCompletionDrain::new(Some(Rc::clone(&connection)));
        let mut second = ReplayCompletionDrain::new(Some(Rc::clone(&connection)));
        push_queued(&mut first, REPLAY_COMPLETION_WINDOW / 2).await;
        push_queued(&mut second, REPLAY_COMPLETION_WINDOW / 2).await;
        {
            let mut one = std::pin::pin!(push_queued(&mut first, 1));
            let mut other = std::pin::pin!(push_queued(&mut second, 1));
            assert!(futures::poll!(one.as_mut()).is_pending());
            assert!(futures::poll!(other.as_mut()).is_pending());
            written.send_replace(1);
            assert!(futures::poll!(one.as_mut()).is_ready());
            assert!(futures::poll!(other.as_mut()).is_pending());
            written.send_replace(2);
            assert!(futures::poll!(other.as_mut()).is_ready());
        }

        // The next replay starts from what is written by then
        drop((first, second));
        written.send_replace(1_000);
        let mut later = ReplayCompletionDrain::new(Some(connection));
        push_queued(&mut later, REPLAY_COMPLETION_WINDOW).await;
        let mut next = std::pin::pin!(push_queued(&mut later, 1));
        assert!(futures::poll!(next.as_mut()).is_pending());
    }

    #[tokio::test]
    async fn drain_all_awaits_fifo_remainder() {
        let mut drain = ReplayCompletionDrain::new(None);
        let (tx0, rx0) = tokio::sync::oneshot::channel();
        let (tx1, rx1) = tokio::sync::oneshot::channel();
        let (tx2, rx2) = tokio::sync::oneshot::channel();
        drain.push(rx0).await;
        drain.push(rx1).await;
        drain.push(rx2).await;
        let drain_all = drain.drain_all();
        tokio::pin!(drain_all);
        tokio::select! {
            _ = &mut drain_all => panic!("drain_all must wait for index 0 first"),
            _ = tokio::task::yield_now() => {}
        }
        tx2.send(Ok(())).ok();
        tokio::select! {
            _ = &mut drain_all => panic!("index 2 ready must not finish drain before 0"),
            _ = tokio::task::yield_now() => {}
        }
        tx0.send(Ok(())).unwrap();
        tx1.send(Ok(())).unwrap();
        drain_all.await;
    }
}
