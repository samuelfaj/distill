// Modified for Distill by Samuel Fajreldines, 2026.
//! Session transcript replay: line peeks, rewind-aware prepare, and bounded streaming load.
//!
//! Invariants:
//! - InProgress `tool_call_update` peeks are typed serde (unknown fields ignored) so `content` / `rawOutput` are not allocated.
//! - Production child/fork replay streams one typed ACP update at a time ([`stream_replay_updates_at`]).
//!   [`load_updates_for_replay_at`] stays a typed materialize-all reference for tests.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use agent_client_protocol as acp;

use super::relocation::RelocationView;
use super::{
    RawLinePeek, RawParamsPeek, RawUpdatePeek, RewindStep, SessionUpdate, SessionUpdateEnvelope,
    filter_rewind_by, filter_rewind_lines, replay_updates_path_in_dir, rewind_step_for_line,
    strip_context_wrappers,
};
use crate::extensions::notification::SessionNotification;
use crate::extensions::notification::SessionUpdate as XaiUpdate;
use crate::session::wire_tags::{
    AVAILABLE_COMMANDS_UPDATE, TOOL_CALL_STATUS_IN_PROGRESS, TOOL_CALL_UPDATE,
};

/// `_meta` key holding the running token count.
/// The serde `rename` below must match it by hand (serde attrs can't reference a const).
const TOTAL_TOKENS_KEY: &str = "totalTokens";
/// `_meta` key holding the per-event id used for cursor-based reconnect.
const EVENT_ID_KEY: &str = "eventId";

/// What to do when cwd hints miss `updates.jsonl`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayLookupFallback {
    #[default]
    Relocation,
    HintedOnly,
}

/// Optional location hints so child `updates.jsonl` lookup can skip a full
/// `~/.grok/sessions` RelocationView scan.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplayPathHint<'a> {
    /// Parent session working directory; tried as `<sessions>/<encoded_cwd>/<child_id>/updates.jsonl`.
    pub parent_cwd: Option<&'a Path>,
    /// Child working directory when it differs from the parent (worktree / custom cwd).
    /// Tried before [`Self::parent_cwd`].
    pub child_cwd: Option<&'a Path>,
    /// When cwd hints miss: scan via [`RelocationView`], or return None.
    pub fallback: ReplayLookupFallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnfinishedSubagent {
    pub(crate) subagent_id: String,
    pub(crate) attempt_id: Option<String>,
    pub(crate) child_session_id: String,
}

#[doc(hidden)]
pub struct PreparedReplay<'a> {
    /// Rewind-filtered replay lines, each borrowed from the input transcript.
    pub lines: Vec<&'a str>,
    pub(crate) mark_replay: bool,
    pub(crate) last_tokens: u64,
    /// Highest `eventId` counter across all live (rewind-filtered) lines.
    /// It re-seeds the process-global event counter on resume so post-load live events keep monotonically increasing ids.
    /// `None` when no line carried a parseable `eventId` (older shell).
    pub(crate) max_event_seq: Option<u64>,
    pub(crate) total_live: usize,
    /// Replayed spawns with no matching finish (a rewind can drop the finish), reconciled on load.
    pub(crate) unfinished_subagents: Vec<UnfinishedSubagent>,
}

/// Gates the caller's post-replay memory purge (`Empty` means nothing was reclaimable).
/// For child hydrate it also gates whether disk proved it can rebuild the transcript.
/// Grok events alone never count as `Emitted`, so an eviction decision can't settle on a file the client cannot rebuild content from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum ReplayEmission {
    Emitted,
    Empty,
}

/// One update forwarded by the streaming child replay.
/// The stream carries ACP transcript updates plus persisted Grok child events (compaction, retry, memory lifecycle) in file order.
/// The file order lets a rebuilt view keep its non-ACP markers.
#[derive(Debug)]
pub enum ReplayedUpdate {
    /// The second field is the persisted line's `_meta` (original `agentTimestampMs`/`turnStartMs`).
    /// That is how rebuilt entries keep their run-time timestamps.
    /// For a collapsed ToolCall it is the completing line's meta; `None` for start-only tools flushed at EOF.
    Acp(acp::SessionUpdate, Option<acp::Meta>),
    Xai(XaiUpdate),
}

/// Collapses a ToolCall and its ToolCallUpdates into one ToolCall during replay.
/// Parent forward never flushes leftovers (cursor/`_meta.eventId` contract).
/// Child stream EOF calls [`Self::take_pending`] so start-only tools still hydrate.
pub(crate) struct ReplayToolCollapser {
    pending: HashMap<acp::ToolCallId, acp::ToolCall>,
}

impl ReplayToolCollapser {
    pub(crate) fn new() -> Self {
        Self {
            pending: HashMap::new(),
        }
    }

    /// Ingest one ACP update. `None` means hold or drop (do not forward yet).
    pub(crate) fn push(&mut self, update: acp::SessionUpdate) -> Option<acp::SessionUpdate> {
        match update {
            acp::SessionUpdate::AvailableCommandsUpdate(_) => None,
            acp::SessionUpdate::ToolCall(tc) => {
                if matches!(
                    tc.status,
                    acp::ToolCallStatus::Completed | acp::ToolCallStatus::Failed
                ) {
                    return Some(acp::SessionUpdate::ToolCall(tc));
                }
                self.pending.insert(tc.tool_call_id.clone(), tc);
                None
            }
            acp::SessionUpdate::ToolCallUpdate(mut u) => match u.fields.status {
                Some(acp::ToolCallStatus::Completed) | Some(acp::ToolCallStatus::Failed) => {
                    if let Some(mut base) = self.pending.remove(&u.tool_call_id) {
                        base.update(std::mem::take(&mut u.fields));
                        return Some(acp::SessionUpdate::ToolCall(base));
                    }
                    Some(acp::SessionUpdate::ToolCallUpdate(u))
                }
                None => {
                    if let Some(base) = self.pending.get_mut(&u.tool_call_id) {
                        base.update(std::mem::take(&mut u.fields));
                    }
                    None
                }
                Some(_) => None,
            },
            other => Some(other),
        }
    }

    /// Child-stream EOF: emit ToolCalls that never saw Completed/Failed.
    pub(crate) fn take_pending(&mut self) -> impl Iterator<Item = acp::SessionUpdate> {
        std::mem::take(&mut self.pending)
            .into_values()
            .map(acp::SessionUpdate::ToolCall)
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

/// Load replay-ready typed ACP updates for a session, or `None` when the session or its `updates.jsonl` is missing.
pub fn load_updates_for_replay(
    session_id: &str,
) -> std::io::Result<Option<Vec<acp::SessionUpdate>>> {
    let Some(session_dir) =
        crate::session::persistence::find_persisted_session_dir_by_id_result(session_id)?
    else {
        return Ok(None);
    };
    let Some(updates_path) = replay_updates_path_in_dir(&session_dir) else {
        return Ok(None);
    };
    Ok(Some(collect_replay_updates(&updates_path)?))
}

/// Like [`load_updates_for_replay`], but resolves the session under a specific grok home.
/// Typed, materialize-all replay reader: collects every update into owned `Vec`s.
/// Only tests call it: the `testkit_synth_roundtrip` and `session_load_perf` parity references and the in-crate relocation tests.
#[cfg(any(test, feature = "test-support"))]
pub fn load_updates_for_replay_at(
    session_id: &str,
    distill_home: &std::path::Path,
) -> std::io::Result<Option<Vec<acp::SessionUpdate>>> {
    let Some(updates_path) =
        resolve_replay_updates_path(session_id, distill_home, ReplayPathHint::default())?
    else {
        return Ok(None);
    };
    Ok(Some(collect_replay_updates(&updates_path)?))
}

/// This is the materializing counterpart of the streaming [`for_each_replay_update_in_file`].
fn collect_replay_updates(
    updates_path: &std::path::Path,
) -> std::io::Result<Vec<acp::SessionUpdate>> {
    let mut acp_updates: Vec<acp::SessionUpdate> = Vec::new();
    for_each_replay_update_in_file(updates_path, |u| acp_updates.push(u))?;
    Ok(acp_updates)
}

fn is_safe_session_id_component(session_id: &str) -> bool {
    let mut parts = Path::new(session_id).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

fn try_fast_replay_updates_path(
    session_id: &str,
    distill_home: &Path,
    hint: ReplayPathHint<'_>,
) -> Option<PathBuf> {
    if !is_safe_session_id_component(session_id) {
        return None;
    }
    for cwd in [hint.child_cwd, hint.parent_cwd].into_iter().flatten() {
        let encoded = distill_config::encode_cwd_dirname(&cwd.to_string_lossy());
        let candidate = distill_home.join("sessions").join(encoded).join(session_id);
        if let Some(path) = replay_updates_path_in_dir(&candidate) {
            return Some(path);
        }
    }
    None
}

/// Resolve `updates.jsonl` for `session_id` under `distill_home`, or `None` when the session directory or the file is missing.
/// Shared by the typed `load_updates_for_replay_at` and the streaming [`stream_replay_updates_at`].
pub(crate) fn resolve_replay_updates_path(
    session_id: &str,
    distill_home: &std::path::Path,
    hint: ReplayPathHint<'_>,
) -> std::io::Result<Option<std::path::PathBuf>> {
    match try_fast_replay_updates_path(session_id, distill_home, hint) {
        Some(path) => return Ok(Some(path)),
        None if hint.fallback == ReplayLookupFallback::HintedOnly => {
            // The cwd hints missed; skip the RelocationView scan, which would run on the UI thread
            return Ok(None);
        }
        None => {}
    }
    let sessions_root = distill_home.join("sessions");
    let view = RelocationView::load_for_sessions_root(&sessions_root).map_err(io::Error::other)?;
    let Some(session_dir) = view
        .find_persisted_session_dir(session_id)
        .map_err(io::Error::other)?
    else {
        return Ok(None);
    };
    Ok(replay_updates_path_in_dir(&session_dir))
}

/// Invoke `f` once per client-replay ACP update for a session under `distill_home`, never building the full typed `Vec`.
/// Skips ACU / InProgress lines before full notification serde and collapses a ToolCall with its updates.
/// The typed [`load_updates_for_replay_at`] reference does not skip those.
pub fn stream_replay_updates_at<F: FnMut(acp::SessionUpdate)>(
    session_id: &str,
    distill_home: &std::path::Path,
    mut f: F,
) -> std::io::Result<ReplayEmission> {
    stream_replay_updates_at_hinted(
        session_id,
        distill_home,
        ReplayPathHint::default(),
        |update| {
            if let ReplayedUpdate::Acp(update, _) = update {
                f(update);
            }
        },
    )
}

/// Whether replaying `session_id`'s persisted transcript would emit at least one ACP update ([`ReplayEmission::Emitted`]), without applying anything.
/// Grok-only, torn, or catalog-only content replays `Empty`.
/// `false` and `Err` both mean "keep the in-memory copy".
pub fn replay_would_emit(
    session_id: &str,
    distill_home: &std::path::Path,
    hint: ReplayPathHint<'_>,
) -> std::io::Result<bool> {
    let Some(path) = resolve_replay_updates_path(session_id, distill_home, hint)? else {
        return Ok(false);
    };
    let raw_contents = std::fs::read_to_string(&path)?;
    for line in rewind_filtered_live(&raw_contents) {
        if line_is_dropped_on_replay(line) {
            continue;
        }
        let Ok(SessionUpdate::Acp(notif)) = SessionUpdateEnvelope::from_str(line) else {
            continue;
        };
        // Mirrors [`ReplayToolCollapser`]
        // Every parsed ACP line reaches the stream (directly, merged into its ToolCall, or via the EOF pending flush)
        // The exceptions are a command catalog and a ToolCallUpdate that never completes and has no base to merge into
        match notif.update {
            acp::SessionUpdate::AvailableCommandsUpdate(_) => {}
            acp::SessionUpdate::ToolCallUpdate(u) => {
                if matches!(
                    u.fields.status,
                    Some(acp::ToolCallStatus::Completed) | Some(acp::ToolCallStatus::Failed)
                ) {
                    return Ok(true);
                }
            }
            _ => return Ok(true),
        }
    }
    Ok(false)
}

/// [`stream_replay_updates_at`] with parent/child cwd hints so child hydrate can skip a full sessions-root scan on the common encoded-cwd path.
/// Persisted Grok child events are forwarded in file order (see [`ReplayedUpdate`]).
pub fn stream_replay_updates_at_hinted<F: FnMut(ReplayedUpdate)>(
    session_id: &str,
    distill_home: &std::path::Path,
    hint: ReplayPathHint<'_>,
    mut f: F,
) -> std::io::Result<ReplayEmission> {
    let Some(updates_path) = resolve_replay_updates_path(session_id, distill_home, hint)? else {
        return Ok(ReplayEmission::Empty);
    };
    let raw_contents = std::fs::read_to_string(&updates_path)?;
    let live = rewind_filtered_live(&raw_contents);
    let mut collapser = ReplayToolCollapser::new();
    let mut forwarded = false;
    for line in live {
        if line_is_dropped_on_replay(line) {
            continue;
        }
        match SessionUpdateEnvelope::from_str(line) {
            Ok(SessionUpdate::Acp(notif)) => {
                let notif = *notif;
                let update = strip_context_wrappers(notif.update);
                if let Some(update) = collapser.push(update) {
                    forwarded = true;
                    f(ReplayedUpdate::Acp(update, notif.meta));
                }
            }
            Ok(SessionUpdate::Xai(notif)) => f(ReplayedUpdate::Xai(notif.update)),
            Err(e) => tracing::debug!(error = %e, "skipping unparseable replay line"),
        }
    }
    for update in collapser.take_pending() {
        forwarded = true;
        f(ReplayedUpdate::Acp(update, None));
    }
    Ok(if forwarded {
        ReplayEmission::Emitted
    } else {
        ReplayEmission::Empty
    })
}

/// Typed-load core: rewind-filter and forward every ACP update (including ACU).
/// Not used by [`stream_replay_updates_at`] (that path peeks and collapses).
pub(crate) fn for_each_replay_update_in_file<F: FnMut(acp::SessionUpdate)>(
    updates_path: &std::path::Path,
    mut f: F,
) -> std::io::Result<bool> {
    let raw_contents = std::fs::read_to_string(updates_path)?;
    let live = rewind_filtered_live(&raw_contents);
    let mut forwarded = false;
    for line in live {
        match SessionUpdateEnvelope::from_str(line) {
            Ok(SessionUpdate::Acp(notif)) => {
                forwarded = true;
                f(strip_context_wrappers(notif.update));
            }
            Ok(SessionUpdate::Xai(_)) => {}
            Err(e) => tracing::debug!(error = %e, "skipping unparseable replay line"),
        }
    }
    Ok(forwarded)
}

fn rewind_filtered_live(raw: &str) -> Vec<&str> {
    filter_rewind_lines(raw.lines().filter(|l| !l.trim().is_empty()).collect())
}

/// What a persisted line says about a subagent's lifetime.
enum SubagentStep {
    Spawned(UnfinishedSubagent),
    Finished { subagent_id: String },
}

/// The substring pre-filter keeps non-subagent lines off the JSON path.
fn subagent_step(line: &str) -> Option<SubagentStep> {
    if !line.contains("subagent_spawned") && !line.contains("subagent_finished") {
        return None;
    }
    let raw = serde_json::from_str::<RawLinePeek<'_>>(line)
        .ok()
        .and_then(|e| e.params.map(|p| p.get()))
        .unwrap_or(line);
    match serde_json::from_str::<SessionNotification>(raw)
        .ok()?
        .update
    {
        XaiUpdate::SubagentSpawned {
            subagent_id,
            attempt_id,
            child_session_id,
            ..
        } => Some(SubagentStep::Spawned(UnfinishedSubagent {
            subagent_id,
            attempt_id,
            child_session_id,
        })),
        XaiUpdate::SubagentFinished { subagent_id, .. } => {
            Some(SubagentStep::Finished { subagent_id })
        }
        _ => None,
    }
}

/// Unpaired spawns across the rewind-filtered timeline.
fn unfinished_subagents(steps: impl Iterator<Item = SubagentStep>) -> Vec<UnfinishedSubagent> {
    let mut pending: std::collections::BTreeMap<String, UnfinishedSubagent> =
        std::collections::BTreeMap::new();
    for step in steps {
        match step {
            SubagentStep::Spawned(subagent) => {
                pending.insert(subagent.subagent_id.clone(), subagent);
            }
            SubagentStep::Finished { subagent_id } => {
                pending.remove(&subagent_id);
            }
        }
    }
    pending.into_values().collect()
}

#[cfg(test)]
pub(crate) fn collect_unfinished_subagents(filtered: &[&str]) -> Vec<UnfinishedSubagent> {
    unfinished_subagents(filtered.iter().filter_map(|line| subagent_step(line)))
}

/// The raw `_meta` object of a persisted line, if any, without allocating a `serde_json::Value`.
/// Handles both the enveloped (`{method,params}`) and legacy (params-at-top-level) on-disk formats.
fn line_meta(line: &str) -> Option<&serde_json::value::RawValue> {
    let env = serde_json::from_str::<RawLinePeek<'_>>(line).ok()?;
    let raw = env.params.map(|p| p.get()).unwrap_or(line);
    serde_json::from_str::<RawParamsPeek<'_>>(raw).ok()?.meta
}

/// Catalog lines stay on disk but are re-advertised after every `session/load`, so replay skips them.
/// The typed peek ignores the huge `availableCommands` array.
pub(crate) fn line_is_available_commands_update(line: &str) -> bool {
    line.contains(&*AVAILABLE_COMMANDS_UPDATE)
        && peek_line_update(line).is_some_and(|u| u.session_update == *AVAILABLE_COMMANDS_UPDATE)
}

/// Fat 100ms bash `tool_call_update`s: typed peek of `sessionUpdate` and `status` only (unknown fields ignored).
/// Completed/Failed and `status: None` stay.
pub(crate) fn line_is_in_progress_tool_call_update(line: &str) -> bool {
    if !line.contains(&*TOOL_CALL_UPDATE) || !line.contains(&*TOOL_CALL_STATUS_IN_PROGRESS) {
        return false;
    }
    peek_line_update(line).is_some_and(|u| {
        u.session_update == *TOOL_CALL_UPDATE
            && u.status == Some(TOOL_CALL_STATUS_IN_PROGRESS.as_str())
    })
}

fn peek_line_update(line: &str) -> Option<RawUpdatePeek<'_>> {
    let env = serde_json::from_str::<RawLinePeek<'_>>(line).ok()?;
    let raw = env.params.map(|p| p.get()).unwrap_or(line);
    serde_json::from_str::<RawParamsPeek<'_>>(raw).ok()?.update
}

pub(crate) fn line_is_dropped_on_replay(line: &str) -> bool {
    line_is_available_commands_update(line) || line_is_in_progress_tool_call_update(line)
}

/// Extract `totalTokens` from a line's `_meta` without allocating a `serde_json::Value`.
fn meta_total_tokens(meta: &serde_json::value::RawValue) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct TokensPeek {
        #[serde(rename = "totalTokens")]
        total_tokens: Option<u64>,
    }
    serde_json::from_str::<TokensPeek>(meta.get())
        .ok()
        .and_then(|t| t.total_tokens)
}

/// A line's `_meta.eventId`, if any. Cheap peek (no `Value`).
fn meta_event_id(meta: &serde_json::value::RawValue) -> Option<std::borrow::Cow<'_, str>> {
    #[derive(serde::Deserialize)]
    struct EventIdPeek<'a> {
        #[serde(rename = "eventId", borrow)]
        event_id: Option<std::borrow::Cow<'a, str>>,
    }
    serde_json::from_str::<EventIdPeek<'_>>(meta.get())
        .ok()
        .and_then(|e| e.event_id)
}

/// Where one line is in a transcript.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineSpan {
    start: u64,
    len: usize,
}

/// Read a transcript one line at a time and keep what `peek` makes of each live line, plus the bytes read.
/// Blank lines and rewound branches are left out. The text itself is never held: a long session's transcript is hundreds of megabytes.
pub(crate) fn peek_live_lines<T>(
    mut reader: impl io::BufRead,
    mut peek: impl FnMut(&str, LineSpan) -> T,
) -> io::Result<(Vec<T>, u64)> {
    let mut lines: Vec<(RewindStep, T)> = Vec::new();
    let mut offset = 0u64;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = reader.read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        let start = offset;
        offset += read as u64;
        let Ok(line) = std::str::from_utf8(&buf) else {
            tracing::debug!(start, "skipping undecodable transcript line");
            continue;
        };
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            continue;
        }
        let span = LineSpan {
            start,
            len: line.len(),
        };
        lines.push((rewind_step_for_line(line), peek(line, span)));
    }
    let live = filter_rewind_by(lines, |(step, _)| *step);
    Ok((live.into_iter().map(|(_, kept)| kept).collect(), offset))
}

/// Reads planned lines back from their transcript, in ascending order.
pub(crate) struct SpanReader<R> {
    reader: io::BufReader<R>,
    position: u64,
    line: Vec<u8>,
}

impl<R: io::Read + io::Seek> SpanReader<R> {
    pub(crate) fn new(mut transcript: R) -> io::Result<Self> {
        transcript.rewind()?;
        Ok(Self {
            reader: io::BufReader::new(transcript),
            position: 0,
            line: Vec::new(),
        })
    }

    pub(crate) fn read(&mut self, span: LineSpan) -> io::Result<&str> {
        let skip = i64::try_from(span.start - self.position).map_err(io::Error::other)?;
        self.reader.seek_relative(skip)?;
        self.line.resize(span.len, 0);
        io::Read::read_exact(&mut self.reader, &mut self.line)?;
        self.position = span.start + span.len as u64;
        std::str::from_utf8(&self.line).map_err(io::Error::other)
    }
}

/// [`PreparedReplay`] without the text: the lines are where the transcript has them.
pub(crate) struct ReplayPlan {
    pub(crate) lines: Vec<LineSpan>,
    pub(crate) mark_replay: bool,
    pub(crate) last_tokens: u64,
    pub(crate) max_event_seq: Option<u64>,
    pub(crate) total_live: usize,
    pub(crate) unfinished_subagents: Vec<UnfinishedSubagent>,
    /// Bytes of the transcript this plan covers.
    pub(crate) end_offset: u64,
}

/// What planning keeps of one live line.
struct PlannedLine {
    span: LineSpan,
    is_dropped: bool,
    has_event_id: bool,
    is_cursor: bool,
    event_seq: Option<u64>,
    total_tokens: Option<u64>,
    subagent: Option<Box<SubagentStep>>,
}

impl PlannedLine {
    fn new(line: &str, span: LineSpan, cursor: Option<&str>) -> Self {
        let has_meta = line.contains(EVENT_ID_KEY) || line.contains(TOTAL_TOKENS_KEY);
        let meta = has_meta.then(|| line_meta(line)).flatten();
        let event_id = meta.and_then(meta_event_id);
        Self {
            span,
            is_dropped: line_is_dropped_on_replay(line),
            has_event_id: event_id.is_some(),
            is_cursor: event_id.is_some() && event_id.as_deref() == cursor,
            event_seq: event_id
                .as_deref()
                .and_then(|id| id.rsplit('-').next())
                .and_then(|seq| seq.parse().ok()),
            total_tokens: meta.and_then(meta_total_tokens),
            subagent: subagent_step(line).map(Box::new),
        }
    }
}

/// Rewind-filter, resolve the reconnect cursor, drop redundant command catalogs and InProgress tool_call_updates, and scan `totalTokens`.
/// The cursor is resolved before dropping ACUs / InProgress lines: an idle client often reconnects with one of those `eventId`s as its cursor.
/// Resolving against the inclusive set keeps reconnect incremental instead of a full replay.
pub(crate) fn plan_replay(
    transcript: impl io::BufRead,
    cursor: Option<&str>,
) -> io::Result<ReplayPlan> {
    let (mut live, end_offset) = peek_live_lines(transcript, |line, span| {
        PlannedLine::new(line, span, cursor)
    })?;

    let cursor_pos = cursor
        .and_then(|_| live.iter().rposition(|line| line.is_cursor))
        .filter(|&pos| {
            let bounded = live
                .iter()
                .skip(pos + 1)
                .all(|line| line.is_dropped || line.has_event_id);
            if !bounded {
                tracing::warn!(
                    "replay: post-cursor tail contains eventId-less lines; full replay instead"
                );
            }
            bounded
        });
    let start = cursor_pos.map_or(0, |pos| pos + 1);

    Ok(ReplayPlan {
        mark_replay: cursor_pos.is_none(),
        last_tokens: live
            .iter()
            .rev()
            .find_map(|line| line.total_tokens)
            .unwrap_or(0),
        max_event_seq: live.iter().filter_map(|line| line.event_seq).max(),
        total_live: live.iter().filter(|line| !line.is_dropped).count(),
        unfinished_subagents: unfinished_subagents(
            live.iter_mut()
                .filter_map(|line| line.subagent.take())
                .map(|step| *step),
        ),
        lines: live
            .iter()
            .skip(start)
            .filter(|line| !line.is_dropped)
            .map(|line| line.span)
            .collect(),
        end_offset,
    })
}

/// [`plan_replay`] over a transcript that is already in memory.
#[doc(hidden)]
pub fn prepare_replay_lines<'a>(contents: &'a str, cursor: Option<&str>) -> PreparedReplay<'a> {
    let plan = plan_replay(contents.as_bytes(), cursor).expect("a slice reads without errors");
    let line = |span: &LineSpan| {
        let start = span.start as usize;
        contents.get(start..start + span.len)
    };
    PreparedReplay {
        lines: plan.lines.iter().filter_map(line).collect(),
        mark_replay: plan.mark_replay,
        last_tokens: plan.last_tokens,
        max_event_seq: plan.max_event_seq,
        total_live: plan.total_live,
        unfinished_subagents: plan.unfinished_subagents,
    }
}

/// Blank-strip, drop redundant command catalogs and InProgress tool updates, and rewind-filter a raw `updates.jsonl` segment.
/// Shared by the delta-replay path (which has no reconnect cursor).
/// The initial replay path is [`prepare_replay_lines`].
pub(crate) fn filter_delta_replay_lines(contents: &str) -> Vec<&str> {
    let live: Vec<&str> = contents
        .lines()
        .filter(|l| !l.trim().is_empty() && !line_is_dropped_on_replay(l))
        .collect();
    filter_rewind_lines(live)
}
