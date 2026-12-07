// Modified for Distill by Samuel Fajreldines, 2026.
//! Per-turn distribution ledger: which model, at which effort, did how much.
//!
//! Every round of the agent loop notes the model and effort it will run with
//! (after the decision layer has had its say), and the response's usage lands on
//! the round noted last. At turn end the rows become the "where did this task
//! go" report that rides the turn-completed payload.

use std::time::Instant;

/// One (model, effort) pair as the turn end reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LedgerRow {
    pub model: String,
    pub effort: Option<String>,
    /// Model calls made with this pair (a retry counts: it was another call).
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl LedgerRow {
    /// Total tokens billed for this pair (input + output).
    pub(crate) fn tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Holds a [`crate::session::SessionModelSwitch`] without requiring `Debug` on it.
#[derive(Default)]
pub(crate) struct DeferredModelSwitch(pub(crate) Option<crate::session::SessionModelSwitch>);

impl std::fmt::Debug for DeferredModelSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Some(..)" } else { "None" })
    }
}

/// B6 (work shape): one background ask about a request.
#[derive(Debug)]
pub(crate) struct WorkShapeAsk {
    /// The turn the request opened.
    pub(crate) turn: u64,
    /// When the ask went out: the wait before the turn's first request is
    /// counted from here.
    pub(crate) started: std::time::Instant,
    /// The answer on its way; `None` once a flush took it.
    pub(crate) answer:
        Option<tokio::task::JoinHandle<Option<distill_workspace::jev::JevAnswerSet>>>,
}

/// The turn's model/effort split. Cheap by construction: one row per pair the
/// turn actually used, so a normal turn holds two or three.
#[derive(Debug, Default)]
pub(crate) struct JevTurnLedger {
    rows: Vec<LedgerRow>,
    /// Row the next response's usage belongs to.
    pending: Option<usize>,
    /// When the turn's first call was noted, i.e. the window its decisions
    /// belong to.
    started: Option<Instant>,
    /// Model id the next request must name, when the decision layer moved the
    /// round off the session model (the chat state still builds the request with
    /// the session id, and the request's own id wins on the wire).
    pending_route: Option<String>,
    /// Whether the pending route is a utility/local request whose payload must
    /// be rewritten for the routed endpoint. Model selection routes keep the
    /// normal reasoning payload and only change the request model.
    pending_route_local: bool,
    /// Final effort to copy onto the request built before sampler preparation.
    /// The outer option distinguishes "prepared and no effort" from "not
    /// prepared".
    pending_request_effort: Option<Option<distill_sampling_types::ReasoningEffort>>,
    /// Palette level the auto decision chose for the next round, when it chose
    /// one (the value that level maps onto travels in the sampler config).
    pending_effort_label: Option<String>,
    /// Pending effort increase for the next call only.
    effort_floor: Option<(String, distill_sampling_types::ReasoningEffort)>,
    /// A review may reserve one higher-effort call per turn, not a sticky floor.
    review_escalated: bool,
    /// What the harness saw of this request: failed calls and recorded checks.
    pub(crate) facts: super::turn_facts::TurnFacts,
    /// B1 intent for the current human turn.
    pub(crate) turn_intent: Option<String>,
    /// B6: the human request whose delegation hint waits for the next model
    /// request, and the hint's text.
    pub(crate) delegation_hint: Option<(String, &'static str)>,
    /// B6 (work shape): the ask of the latest request, started when the
    /// request arrives so it overlaps the turn's other preparation.
    pub(crate) work_shape: Option<WorkShapeAsk>,
    /// The turn whose work-shape advice was open design: the main model builds
    /// the part that carries the decisions itself, so the hands-on reminder
    /// holds for that turn.
    pub(crate) open_design_turn: Option<u64>,
    pub(crate) last_execution: Option<(String, Option<distill_sampling_types::ReasoningEffort>)>,
    /// The session's optional tool families. Session-scoped: draining the turn
    /// keeps it, so the tools array only grows when a later request needs
    /// another family.
    pub(crate) tool_families: distill_workspace::jev::catalog::routing::ToolFamilySelection,
    /// Optional tools held back by the last turn-start pass where the model takes mid-conversation
    /// tool changes: declared deferred, so a family that joins later keeps the tools array, and
    /// never run if the model names one. Empty elsewhere (held-back tools are simply left out).
    pub(crate) deferred_tools: Vec<crate::sampling::types::ToolDefinition>,
    /// E6: the utility route of an `explore` child failed or no longer fits,
    /// so the rest of the child stays on its own model. Session-scoped:
    /// draining the turn keeps it.
    pub(crate) cheap_agent_off: bool,
    /// B2 tier: a routed tier round failed, so the rest of the turn stays on
    /// the session model. Cleared when the turn drains.
    pub(crate) tier_route_off: bool,
    /// This round runs on a non-main tier model chosen by Jev.
    pub(crate) tier_route_active: bool,
    /// A tier model ran a round, so live history may hold its reasoning.
    /// Session-scoped: survives turn drain, cleared only when a compaction
    /// rewrites history.
    pub(crate) tier_route_touched: bool,
    /// Catalog slug of the non-main tier model the turn route runs on, so a
    /// kept route resumes that exact entry rather than a wire-id lookalike.
    pub(crate) tier_route_slug: Option<String>,
    /// The client was already told why tier routing is not running.
    /// Session-scoped: the turn drain keeps it, so the notice comes once.
    pub(crate) tier_block_notified: bool,
    /// A model switch that needed an account handoff while a turn ran; applied
    /// when the turn ends. Session-scoped: the turn drain keeps it.
    pub(crate) deferred_model_switch: DeferredModelSwitch,
    /// B8: Auto execution mode bookkeeping for the current request.
    pub(crate) auto_mode: crate::session::acp_session::jev_auto_mode::AutoModeTurn,
    /// Model and effort the last main request was sent with. Session-scoped:
    /// a compaction or recap at the start of the next turn replays that
    /// request's prefix and must send the same effort to read its cache.
    last_main_request: Option<(String, Option<distill_sampling_types::ReasoningEffort>)>,
    /// The model and effort this prompt turn's main rounds stay on where the
    /// effort is part of the cached prefix. Set by a round that chose freely;
    /// dropped by a compaction and by the turn drain.
    turn_route: Option<TurnRouteAnchor>,
    /// Prompt tokens of the last main response: the prefix the next main
    /// request extends, i.e. what an effort switch would re-read uncached.
    /// Session-scoped, like the cache it describes.
    last_main_prompt_tokens: Option<u64>,
    /// Item hashes of the last main Messages request, to name where a later
    /// cache read broke. Session-scoped, like the cache it traces.
    pub(crate) prefix_trace: super::prompt_cache::PrefixTrace,
    /// UltraCode v2 turn review of the current prompt: snapshot, rework and
    /// panel counters, gate clock and status. Keyed by prompt id, so a new
    /// prompt starts from zero.
    pub(crate) ultracode_review: crate::session::goal_classifier::turn_review::TurnReviewState,
    /// B8 stable tools: the full tools array went out under Auto, so a lean
    /// pick keeps sending it while the prompt is large. Session-scoped:
    /// cleared only when a lean mode re-projects a small or compacted prompt.
    pub(crate) auto_full_tools_sent: bool,
    /// How the last drained request ended, for Auto's next request-start
    /// pick. Session-scoped: each drain replaces it.
    pub(crate) previous_turn: Option<crate::session::acp_session::jev_auto_mode::PreviousTurn>,
    /// Escalation ratchet of the current turn: triggers recorded, climbs,
    /// effort level, tier floor. Cleared when the turn drains.
    pub(crate) escalation: super::escalation::EscalationState,
    /// Outcome facts for `events.jsonl`; no decision reads them.
    /// Final-check reminders sent in this session. Session-scoped.
    pub(crate) final_check_reminders: u64,
    /// The pending reminder and what followed it, emitted once when its
    /// request ends.
    pub(crate) final_check_followup: Option<FinalCheckFollowup>,
    /// Streamed output of the reply to the final-check reminder, held back
    /// while it can still turn out to be the bare confirmation token. `Some`
    /// while that reply is open.
    final_check_hold: Option<FinalCheckHold>,
    /// When the last request ended, for F1's follow-up window. Session-scoped.
    pub(crate) last_request_end: Option<Instant>,
    /// Main-loop rounds of the current prompt turn by effective mode id; the
    /// turn outcome record takes them at turn end.
    pub(crate) mode_rounds: std::collections::BTreeMap<&'static str, u64>,
    /// Escalations the current prompt turn made; the turn outcome record
    /// takes it at turn end.
    pub(crate) turn_escalations: u64,
    /// Files whose read the current turn narrowed, so a later read of one
    /// counts as a re-read after selection. Cleared when the turn drains.
    pub(crate) narrowed_reads: std::collections::HashSet<std::path::PathBuf>,
    /// Turn and round in which `read_not_narrowed` was last recorded, so it
    /// is recorded at most once per round.
    pub(crate) read_not_narrowed_round: Option<(String, u64)>,
    /// The turn's one effort decision under a once-per-turn cadence.
    pub(crate) turn_effort: super::mode_effort::TurnEffort,
    /// The level the turn's last answered effort question picked.
    pub(crate) last_answered_effort: Option<(String, distill_sampling_types::ReasoningEffort)>,
    /// Whether the round being prepared kept the turn's route.
    pub(crate) round_route_kept: bool,
    /// Failed tools and failed check runs when the last main response
    /// arrived; more now means this round follows a failure.
    failures_at_last_response: u64,
    /// The turn-start skill-relevance line nothing awaited, with its turn.
    pub(crate) late_skill_hint: Option<(u64, tokio::task::JoinHandle<Option<String>>)>,
    /// `(turn, round)` that last recorded a skipped utility selection.
    pub(crate) utility_skip_recorded: Option<(u64, u64)>,
}

/// What a request did after its final-check reminder.
#[derive(Debug, Default)]
pub(crate) struct FinalCheckFollowup {
    pub(crate) reminder_seq: u64,
    /// Working-tree marker at the reminder.
    pub(crate) worktree: Option<String>,
    pub(crate) tool_rounds: u64,
    /// Round of the last tool result counted in `tool_rounds`.
    pub(crate) last_round: Option<u64>,
    pub(crate) edited: bool,
    pub(crate) delivered: bool,
    pub(crate) fixed_token: bool,
}

/// One reasoning event of the reply to the final-check reminder.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeldReasoning {
    Thought(String),
    /// The signature that closes a thinking block.
    Completed(String),
}

/// What the reply to the final-check reminder streamed while it was held.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FinalCheckHold {
    /// The reply's reasoning, in the order the model produced it. It is sent
    /// only when the reply has no text of its own: a thought sent after the
    /// final answer makes a client close that answer, so whatever follows
    /// (the reply's text, the UltraCode status line) becomes a message of
    /// its own and replaces the answer as the turn's last word.
    pub(crate) reasoning: Vec<HeldReasoning>,
    pub(crate) text: String,
    /// Set for a response that follows the reply's tool calls. Those calls
    /// already closed the answer in the client, so only the text is held, in
    /// case it is the bare token, and it leaves as it was written.
    pub(crate) after_tool_calls: bool,
}

impl FinalCheckHold {
    /// What a real reply sends the client of what it held: its reasoning,
    /// then its text as message chunks.
    ///
    /// A reply that opens with text adds to the earlier final message, so the
    /// text leaves as that message's next paragraph and the reasoning stays
    /// behind: a client that shows a turn's last message as its reply would
    /// otherwise show the addition alone and hide the answer it adds to. A
    /// reply with no text yet goes on to call tools and keeps its reasoning.
    ///
    /// The paragraph break is a chunk of its own. A client that opens a new
    /// block for every response drops a blank chunk that would open one, and
    /// would render a break glued to the text as blank lines above it.
    pub(crate) fn released(self) -> (Vec<HeldReasoning>, Vec<String>) {
        if self.after_tool_calls {
            let text = Some(self.text).filter(|text| !text.is_empty());
            return (self.reasoning, text.into_iter().collect());
        }
        if self.text.trim().is_empty() {
            let blank = Some(self.text).filter(|text| !text.is_empty());
            return (self.reasoning, blank.into_iter().collect());
        }
        (
            Vec::new(),
            vec!["\n\n".to_owned(), self.text.trim_start().to_owned()],
        )
    }
}

/// Prompt size under which a main round may still change its effort mid-turn.
///
/// On a backend whose cache is keyed by effort, a switch re-reads the whole
/// prompt uncached. Under 16k tokens that costs about what a cached read of a
/// 160k-token prompt does (cached input bills at roughly a tenth), so one
/// ordinary late round; above it the miss grows with every round the turn has
/// run, which is the cost the turn route exists to avoid.
pub(crate) const EFFORT_SWITCH_FREE_PROMPT_TOKENS: u64 = 16_384;

/// A main round's model and effort, as the turn route keeps them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnRoute {
    pub model: String,
    pub effort: Option<distill_sampling_types::ReasoningEffort>,
}

#[derive(Debug, Clone)]
struct TurnRouteAnchor {
    /// Prompt turn the route was chosen in; another turn chooses again.
    turn: u64,
    /// Session model the round started from, so a model switch chooses again.
    session_model: String,
    mode: distill_tool_types::ExecutionMode,
    route: TurnRoute,
    failed_tool_count: u64,
}

impl JevTurnLedger {
    /// Opens the reply to the final-check reminder: its output is held back.
    pub(crate) fn begin_final_check_hold(&mut self) {
        self.final_check_hold = Some(FinalCheckHold::default());
    }

    /// Opens a response that follows the tool calls of the reply to the
    /// final-check reminder. The work the reply went back to can end on the
    /// bare token too, so the text of each such response is held back. Its
    /// reasoning is not: thoughts keep streaming while the reply works.
    pub(crate) fn begin_final_check_hold_after_tool_calls(&mut self) {
        self.final_check_hold = Some(FinalCheckHold {
            after_tool_calls: true,
            ..FinalCheckHold::default()
        });
    }

    /// Drops output held from an abandoned attempt; a retry streams from scratch.
    pub(crate) fn restart_final_check_hold(&mut self) {
        if let Some(held) = self.final_check_hold.as_mut() {
            *held = FinalCheckHold {
                after_tool_calls: held.after_tool_calls,
                ..FinalCheckHold::default()
            };
        }
    }

    /// The open hold, when it also holds reasoning.
    fn reasoning_hold(&mut self) -> Option<&mut FinalCheckHold> {
        self.final_check_hold
            .as_mut()
            .filter(|held| !held.after_tool_calls)
    }

    /// The reasoning chunk that may go to the client: none while the reply is
    /// open, since its reasoning is released or dropped with its text.
    pub(crate) fn hold_final_check_thought(&mut self, chunk: String) -> Option<String> {
        let Some(held) = self.reasoning_hold() else {
            return Some(chunk);
        };
        match held.reasoning.last_mut() {
            Some(HeldReasoning::Thought(thought)) => thought.push_str(&chunk),
            _ => held.reasoning.push(HeldReasoning::Thought(chunk)),
        }
        None
    }

    /// The thinking-block signature that may go to the client: none while the
    /// reply is open, so it stays behind the thoughts it closes.
    pub(crate) fn hold_final_check_signature(&mut self, signature: String) -> Option<String> {
        let Some(held) = self.reasoning_hold() else {
            return Some(signature);
        };
        held.reasoning.push(HeldReasoning::Completed(signature));
        None
    }

    /// The message chunks a streamed text chunk lets go to the client. While
    /// the reply is open and its text is still a prefix of `token`, none; once
    /// it cannot be the token, the held text is released with this chunk, as
    /// the continuation of the earlier final message.
    pub(crate) fn filter_final_check_chunk(&mut self, chunk: String, token: &str) -> Vec<String> {
        let Some(held) = self.final_check_hold.as_mut() else {
            return vec![chunk];
        };
        held.text.push_str(&chunk);
        if token.starts_with(held.text.trim()) {
            return Vec::new();
        }
        self.final_check_hold
            .take()
            .map(|held| held.released().1)
            .unwrap_or_default()
    }

    /// Closes the reply and returns what is still held, if anything.
    pub(crate) fn take_final_check_hold(&mut self) -> Option<FinalCheckHold> {
        self.final_check_hold
            .take()
            .filter(|held| !held.reasoning.is_empty() || !held.text.is_empty())
    }

    pub(crate) fn set_turn_intent(&mut self, intent: impl Into<String>) {
        self.turn_intent = Some(intent.into());
    }

    /// Notes the model and effort the next call will run with.
    ///
    /// Re-noting the same pair (a retry) bumps its call count instead of adding
    /// a row.
    pub(crate) fn note_round(&mut self, model: impl Into<String>, effort: Option<String>) {
        let model = model.into();
        let index = match self
            .rows
            .iter()
            .position(|row| row.model == model && row.effort == effort)
        {
            Some(index) => index,
            None => {
                self.rows.push(LedgerRow {
                    model,
                    effort,
                    ..Default::default()
                });
                self.rows.len() - 1
            }
        };
        if let Some(row) = self.rows.get_mut(index) {
            row.requests = row.requests.saturating_add(1);
        }
        self.pending = Some(index);
        self.started.get_or_insert_with(Instant::now);
    }

    /// Attributes one response's usage to the round noted last.
    ///
    /// Usage that arrives with no pending round (a subagent fold, a side call)
    /// is ignored rather than guessed at: the report only claims what it knows.
    pub(crate) fn add_usage(&mut self, input_tokens: u64, output_tokens: u64) {
        let Some(index) = self.pending else {
            return;
        };
        if let Some(row) = self.rows.get_mut(index) {
            row.input_tokens = row.input_tokens.saturating_add(input_tokens);
            row.output_tokens = row.output_tokens.saturating_add(output_tokens);
        }
        self.last_main_prompt_tokens = Some(input_tokens);
        self.failures_at_last_response = self.failure_count();
    }

    /// Failed tool calls plus failed runs of recorded checks so far.
    fn failure_count(&self) -> u64 {
        let failed_checks: u64 = self
            .facts
            .recorded_checks()
            .iter()
            .filter(|check| check.outcome == super::turn_facts::CheckOutcome::Failed)
            .map(|check| u64::from(check.failures))
            .sum();
        self.facts.failed_tool_count().saturating_add(failed_checks)
    }

    /// Whether a tool failed, or a recorded check failed, since the last main
    /// response: the round being prepared follows a failure.
    pub(crate) fn follows_failure(&self) -> bool {
        self.failure_count() > self.failures_at_last_response
    }

    /// Prompt tokens of the last main response whose prefix may be reused.
    pub(crate) fn last_main_prompt_tokens(&self) -> Option<u64> {
        self.last_main_prompt_tokens
    }

    /// Whether a lean mode under Auto keeps the full tools array: it already
    /// went out, and the prompt is large enough that changing the array would
    /// re-read it uncached at a real cost. After a compaction the prompt size
    /// is unknown, so the array may be rebuilt.
    pub(crate) fn keeps_full_tools(&self) -> bool {
        self.auto_full_tools_sent
            && self
                .last_main_prompt_tokens
                .is_some_and(|tokens| tokens >= EFFORT_SWITCH_FREE_PROMPT_TOKENS)
    }

    /// Changed tools or rewritten history cannot reuse the previous prefix.
    /// Keep usage accounting and foreign reasoning history intact.
    pub(crate) fn invalidate_cached_prompt(&mut self) {
        self.turn_route = None;
        self.last_main_prompt_tokens = None;
    }

    /// The route a main round of `turn` started from `session_model` must keep:
    /// the one an earlier round of the same turn chose. `None` lets the round
    /// choose: a new turn, another session model, no round chosen yet (or a
    /// compaction since), or a prompt still small enough that a cache miss is
    /// cheap.
    pub(crate) fn kept_turn_route(
        &self,
        turn: u64,
        session_model: &str,
        reuse_small_prompt: bool,
        mode: distill_tool_types::ExecutionMode,
    ) -> Option<TurnRoute> {
        let anchor = self.turn_route.as_ref()?;
        if anchor.turn != turn
            || anchor.session_model != session_model
            || anchor.mode != mode
            || (reuse_small_prompt && anchor.failed_tool_count != self.facts.failed_tool_count())
        {
            return None;
        }
        if !reuse_small_prompt
            && self
                .last_main_prompt_tokens
                .is_none_or(|tokens| tokens < EFFORT_SWITCH_FREE_PROMPT_TOKENS)
        {
            return None;
        }
        Some(anchor.route.clone())
    }

    /// Records the route a freely chosen main round of `turn` runs with.
    pub(crate) fn anchor_turn_route(
        &mut self,
        turn: u64,
        session_model: impl Into<String>,
        route: TurnRoute,
        mode: distill_tool_types::ExecutionMode,
    ) {
        self.turn_route = Some(TurnRouteAnchor {
            turn,
            session_model: session_model.into(),
            route,
            mode,
            failed_tool_count: self.facts.failed_tool_count(),
        });
    }

    /// The route a once-per-turn cadence keeps: the one this turn's round
    /// chose, at any prompt size and after a failed tool too. `None` for a
    /// new turn, another session model or mode, or no route chosen yet.
    pub(crate) fn per_turn_route(
        &self,
        turn: u64,
        session_model: &str,
        mode: distill_tool_types::ExecutionMode,
    ) -> Option<TurnRoute> {
        let anchor = self.turn_route.as_ref()?;
        (anchor.turn == turn && anchor.session_model == session_model && anchor.mode == mode)
            .then(|| anchor.route.clone())
    }

    /// Replaces the route later rounds keep, leaving what it is anchored to.
    pub(crate) fn replace_turn_route(&mut self, route: TurnRoute) {
        if let Some(anchor) = self.turn_route.as_mut() {
            anchor.route = route;
        }
    }

    /// The effort later rounds of the turn keep, when a route is anchored.
    pub(crate) fn turn_route_effort(
        &self,
    ) -> Option<Option<distill_sampling_types::ReasoningEffort>> {
        self.turn_route.as_ref().map(|anchor| anchor.route.effort)
    }

    /// A compaction rewrote the prompt, so the cache the turn route protects is
    /// gone and the next round may choose again.
    pub(crate) fn note_compaction(&mut self) {
        self.invalidate_cached_prompt();
        self.tier_route_slug = None;
        self.tier_route_touched = false;
    }

    /// When this turn's first call was noted (the window its decisions belong to).
    pub(crate) fn window_start(&self) -> Option<Instant> {
        self.started
    }

    /// Remembers the model id this round's request must name (a routed call).
    pub(crate) fn set_pending_route(&mut self, model: impl Into<String>) {
        self.pending_route = Some(model.into());
        self.pending_route_local = false;
    }

    /// Records a local/utility route that needs the local payload rules.
    pub(crate) fn set_pending_local_route(&mut self, model: impl Into<String>) {
        self.pending_route = Some(model.into());
        self.pending_route_local = true;
    }

    /// Replaces the final route while retaining whether it is a local utility
    /// route. The final sampler config is the source of truth for the model.
    pub(crate) fn set_pending_route_with_locality(
        &mut self,
        model: impl Into<String>,
        local: bool,
    ) {
        self.pending_route = Some(model.into());
        self.pending_route_local = local;
    }

    /// Remembers the palette level the decision chose for the next round.
    pub(crate) fn set_pending_effort_label(&mut self, level: impl Into<String>) {
        self.pending_effort_label = Some(level.into());
    }

    /// Takes that level: one round reports it, the next one derives its own.
    pub(crate) fn take_pending_effort_label(&mut self) -> Option<String> {
        self.pending_effort_label.take()
    }

    /// Reserves at most one review-driven increase per turn.
    pub(crate) fn raise_effort_floor(
        &mut self,
        level: impl Into<String>,
        value: distill_sampling_types::ReasoningEffort,
    ) -> bool {
        if self.review_escalated {
            return false;
        }
        self.review_escalated = true;
        let level = level.into();
        // No caller names why; `unspecified` until one does.
        crate::jev::emit_outcome_event(None, |round| {
            distill_session_events::Event::EffortFloorRaised {
                level: crate::jev::outcome_id(&level),
                trigger: "unspecified",
                round,
            }
        });
        self.effort_floor = Some((level, value));
        true
    }

    /// The turn's effort floor, as `(level, value)`, when a redo set one.
    pub(crate) fn effort_floor(
        &self,
    ) -> Option<&(String, distill_sampling_types::ReasoningEffort)> {
        self.effort_floor.as_ref()
    }

    pub(crate) fn take_effort_floor(
        &mut self,
    ) -> Option<(String, distill_sampling_types::ReasoningEffort)> {
        self.effort_floor.take()
    }

    /// Whether a routed model is waiting for this round's request.
    pub(crate) fn has_pending_route(&self) -> bool {
        self.pending_route.is_some()
    }

    /// The routed model waiting for this round, for the row's engine label.
    pub(crate) fn pending_route_model(&self) -> Option<String> {
        self.pending_route.clone()
    }

    pub(crate) fn pending_route_is_local(&self) -> bool {
        self.pending_route_local
    }

    pub(crate) fn set_pending_request_effort(
        &mut self,
        effort: Option<distill_sampling_types::ReasoningEffort>,
    ) {
        self.pending_request_effort = Some(effort);
    }

    pub(crate) fn take_pending_request_effort(
        &mut self,
    ) -> Option<Option<distill_sampling_types::ReasoningEffort>> {
        self.pending_request_effort.take()
    }

    pub(crate) fn note_main_request(
        &mut self,
        model: Option<&str>,
        effort: Option<distill_sampling_types::ReasoningEffort>,
    ) {
        self.last_main_request = model.map(|model| (model.to_owned(), effort));
    }

    /// Effort for a request that replays the main prefix on `model`: the one
    /// the last main request sent, since a different effort (thinking setting
    /// on Messages, reasoning field elsewhere) misses the cached prefix. Falls
    /// back to `configured` before any main request, or when the last one ran
    /// on another model (whose cache this request cannot read anyway).
    pub(crate) fn main_replay_effort(
        &self,
        model: &str,
        configured: Option<distill_sampling_types::ReasoningEffort>,
    ) -> Option<distill_sampling_types::ReasoningEffort> {
        match &self.last_main_request {
            Some((last_model, effort)) if last_model == model => *effort,
            _ => configured,
        }
    }

    /// Takes the pending route, if any: the request carries it exactly once.
    pub(crate) fn take_pending_route(&mut self) -> Option<(String, bool)> {
        self.pending_route.take().map(|model| {
            let local = self.pending_route_local;
            self.pending_route_local = false;
            (model, local)
        })
    }

    /// How `prompt_id`'s UltraCode turn review ended (REVIEWED or
    /// UNVERIFIED with a reason), for the turn outcome record; `None` when
    /// that turn was not reviewed.
    pub(crate) fn ultracode_turn_status(
        &self,
        prompt_id: &str,
    ) -> Option<&crate::session::goal_classifier::turn_review::TurnStatus> {
        self.ultracode_review.status_for(prompt_id)
    }

    /// Drains the turn: rows biggest first, then the ledger is empty again.
    pub(crate) fn take_rows(&mut self) -> Vec<LedgerRow> {
        let mut rows = std::mem::take(&mut self.rows);
        self.pending = None;
        self.started = None;
        self.pending_route = None;
        self.pending_route_local = false;
        self.pending_request_effort = None;
        self.pending_effort_label = None;
        self.effort_floor = None;
        self.review_escalated = false;
        self.previous_turn =
            Some(crate::session::acp_session::jev_auto_mode::PreviousTurn::of(&self.facts));
        self.facts = Default::default();
        self.turn_intent = None;
        self.last_execution = None;
        self.turn_route = None;
        self.tier_route_off = false;
        self.tier_route_active = false;
        self.tier_route_slug = None;
        self.auto_mode = Default::default();
        self.escalation = Default::default();
        self.narrowed_reads.clear();
        std::mem::take(&mut self.turn_effort).abort();
        self.last_answered_effort = None;
        self.round_route_kept = false;
        self.failures_at_last_response = 0;
        if let Some(answer) = self.work_shape.take().and_then(|ask| ask.answer) {
            answer.abort();
        }
        if let Some((_, hint)) = self.late_skill_hint.take() {
            hint.abort();
        }
        self.utility_skip_recorded = None;
        rows.sort_by(|a, b| {
            b.tokens()
                .cmp(&a.tokens())
                .then_with(|| a.model.cmp(&b.model))
                .then_with(|| a.effort.cmp(&b.effort))
        });
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "NOTHING_OUTSTANDING";

    /// What a text chunk lets go to the client while the reply may be the token.
    const NOTHING: Vec<String> = Vec::new();

    /// The chunks a released reply continues the answer with.
    fn next_paragraph(text: &str) -> Vec<String> {
        vec!["\n\n".to_owned(), text.to_owned()]
    }

    /// What closing the reply hands back when it held text and no reasoning.
    fn text_only(text: &str) -> Option<FinalCheckHold> {
        Some(FinalCheckHold {
            reasoning: Vec::new(),
            text: text.to_owned(),
            after_tool_calls: false,
        })
    }

    /// The bare confirmation token must never reach a client, whatever the
    /// chunking, or the user's last message becomes the token itself.
    #[test]
    fn the_final_check_token_is_held_back_across_any_chunking() {
        for chunks in [
            vec!["NOTHING_OUTSTANDING"],
            vec!["NOTHING", "_OUT", "STANDING", "\n"],
            vec!["\n", "NOTHING_OUTSTANDING"],
        ] {
            let mut ledger = JevTurnLedger::default();
            ledger.begin_final_check_hold();
            for chunk in chunks {
                assert_eq!(
                    ledger.filter_final_check_chunk(chunk.to_owned(), TOKEN),
                    NOTHING
                );
            }
            assert!(
                ledger.take_final_check_hold().is_some(),
                "the held text is handed back so the caller can drop it as the token"
            );
        }
    }

    /// A real reply that merely starts like the token streams in full, in
    /// order, from the first chunk that rules the token out. It opens a new
    /// paragraph: the client appends it to the answer it was already sent.
    #[test]
    fn a_reply_that_is_not_the_token_is_released_whole() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold();
        assert_eq!(
            ledger.filter_final_check_chunk("NOTHING".into(), TOKEN),
            NOTHING
        );
        assert_eq!(
            ledger.filter_final_check_chunk(" else changed".into(), TOKEN),
            next_paragraph("NOTHING else changed")
        );
        assert_eq!(
            ledger.filter_final_check_chunk(" more".into(), TOKEN),
            vec![" more".to_owned()],
            "once released the rest streams straight through"
        );
        assert_eq!(ledger.take_final_check_hold(), None);
    }

    /// Without a final-check reminder nothing is ever held.
    #[test]
    fn text_streams_untouched_when_no_final_check_is_open() {
        let mut ledger = JevTurnLedger::default();
        assert_eq!(
            ledger.filter_final_check_chunk(TOKEN.into(), TOKEN),
            vec![TOKEN.to_owned()]
        );
    }

    /// A retried stream starts over, so text of the dropped attempt cannot
    /// leak into the next one.
    #[test]
    fn a_restarted_stream_forgets_the_dropped_attempt() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold();
        assert_eq!(
            ledger.filter_final_check_chunk("NOTHING_".into(), TOKEN),
            NOTHING
        );
        ledger.restart_final_check_hold();
        assert_eq!(
            ledger.filter_final_check_chunk("NOTHING_OUTSTANDING".into(), TOKEN),
            NOTHING,
            "the stale 'NOTHING_' would otherwise make this 'NOTHING_NOTHING_OUTSTANDING' and leak"
        );
        assert_eq!(
            ledger.take_final_check_hold(),
            text_only("NOTHING_OUTSTANDING")
        );
    }

    /// The work a reply goes back to can end on the token as well. The tool
    /// calls already closed the answer in the client, so thoughts stream as
    /// usual and only the text waits; a retry must not turn that hold into
    /// one that keeps thoughts back for the rest of the turn.
    #[test]
    fn after_the_replys_tool_calls_only_text_is_held() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold_after_tool_calls();
        ledger.restart_final_check_hold();
        assert_eq!(
            ledger.hold_final_check_thought("Checking again.".into()),
            Some("Checking again.".to_owned())
        );
        assert_eq!(
            ledger.hold_final_check_signature("sig".into()),
            Some("sig".to_owned())
        );
        assert_eq!(
            ledger.filter_final_check_chunk("NOTHING_".into(), TOKEN),
            NOTHING
        );
        assert_eq!(
            ledger.filter_final_check_chunk("OUTSTANDING".into(), TOKEN),
            NOTHING
        );
        assert_eq!(
            ledger.take_final_check_hold().map(|held| held.text),
            Some(TOKEN.to_owned()),
            "the held text is handed back so the caller can drop it as the token"
        );
    }

    /// Text after the reply's tool calls continues nothing: the tool calls
    /// are between it and the answer. It leaves as it was written, without
    /// the paragraph break a reply's own text gets.
    #[test]
    fn text_after_the_replys_tool_calls_is_released_as_written() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold_after_tool_calls();
        assert_eq!(
            ledger.filter_final_check_chunk("NOTHING".into(), TOKEN),
            NOTHING
        );
        assert_eq!(
            ledger.filter_final_check_chunk(" else changed".into(), TOKEN),
            vec!["NOTHING else changed".to_owned()]
        );
        assert_eq!(ledger.take_final_check_hold(), None);

        ledger.begin_final_check_hold_after_tool_calls();
        assert_eq!(
            ledger.filter_final_check_chunk("NOTHING".into(), TOKEN),
            NOTHING
        );
        let cut_short = ledger.take_final_check_hold().expect("held text");
        assert_eq!(
            cut_short.released(),
            (Vec::new(), vec!["NOTHING".to_owned()]),
            "a response that ends while still a prefix of the token is not the token"
        );
    }

    /// A confirmed reply must leave nothing on the wire. Its reasoning, sent
    /// after the final answer, makes a client close that answer, and the
    /// status line the harness appends next then replaces it as the turn's
    /// last message. So reasoning is held with the token, signature included.
    #[test]
    fn reasoning_of_the_final_check_reply_is_held_with_the_token() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold();
        assert_eq!(ledger.hold_final_check_thought("Nothing ".into()), None);
        assert_eq!(ledger.hold_final_check_thought("is left.".into()), None);
        assert_eq!(ledger.hold_final_check_signature("sig".into()), None);
        assert_eq!(
            ledger.filter_final_check_chunk(TOKEN.into(), TOKEN),
            NOTHING
        );
        assert_eq!(
            ledger.take_final_check_hold(),
            Some(FinalCheckHold {
                reasoning: vec![
                    HeldReasoning::Thought("Nothing is left.".to_owned()),
                    HeldReasoning::Completed("sig".to_owned()),
                ],
                text: TOKEN.to_owned(),
                after_tool_calls: false,
            }),
            "the caller gets the whole reply back, to drop it as one"
        );
    }

    /// A reply that adds text to the answer must not put a thought between
    /// the two. A client closes a message at a thought and shows a turn's
    /// last message as its reply, so the addition would be all the user sees
    /// and the answer it adds to would be hidden. The held reasoning is
    /// therefore not released, now or when the reply closes.
    #[test]
    fn a_text_reply_is_released_without_its_reasoning() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold();
        assert_eq!(
            ledger.hold_final_check_thought("One count is off.".into()),
            None
        );
        assert_eq!(ledger.hold_final_check_signature("sig".into()), None);
        assert_eq!(
            ledger.filter_final_check_chunk("It is 12, not 10.".into(), TOKEN),
            next_paragraph("It is 12, not 10.")
        );
        assert_eq!(
            ledger.take_final_check_hold(),
            None,
            "the reasoning left with the hold and cannot be sent later"
        );
        assert_eq!(
            ledger.hold_final_check_thought("later".into()),
            Some("later".to_owned()),
            "once released, reasoning streams straight through again"
        );
    }

    /// The reply's own leading blank lines would stack on the paragraph break
    /// and leave a gap in the answer. The break stays a chunk of its own: a
    /// client that opens a block per response drops it, and would show a
    /// break glued to the text as blank lines at the top of that block.
    #[test]
    fn a_text_reply_starts_exactly_one_paragraph_after_the_answer() {
        let held = FinalCheckHold {
            reasoning: vec![HeldReasoning::Thought("One count is off.".to_owned())],
            text: "\n\n  It is 12, not 10.\n".to_owned(),
            after_tool_calls: false,
        };
        assert_eq!(
            held.released(),
            (Vec::new(), next_paragraph("It is 12, not 10.\n"))
        );
    }

    /// A reply that only calls tools has reasoning and no text; it is still a
    /// real reply, so closing it hands the reasoning back for release. With
    /// no text to add to the answer, the reasoning is sent: it opens the new
    /// work, as in any other round.
    #[test]
    fn a_reply_with_reasoning_and_no_text_still_hands_it_back() {
        for text in ["", "\n"] {
            let mut ledger = JevTurnLedger::default();
            ledger.begin_final_check_hold();
            assert_eq!(
                ledger.hold_final_check_thought("Run it again.".into()),
                None
            );
            if !text.is_empty() {
                assert_eq!(ledger.filter_final_check_chunk(text.into(), TOKEN), NOTHING);
            }
            let reasoning = || vec![HeldReasoning::Thought("Run it again.".to_owned())];
            let closed = ledger.take_final_check_hold();
            assert_eq!(
                closed,
                Some(FinalCheckHold {
                    reasoning: reasoning(),
                    text: text.to_owned(),
                    after_tool_calls: false,
                })
            );
            let chunks = if text.is_empty() {
                NOTHING
            } else {
                vec![text.to_owned()]
            };
            assert_eq!(
                closed.map(FinalCheckHold::released),
                Some((reasoning(), chunks)),
                "text {text:?} adds nothing to the answer, so the reasoning is sent"
            );
        }
    }

    /// Outside the final-check reply reasoning is never delayed.
    #[test]
    fn reasoning_streams_untouched_when_no_final_check_is_open() {
        let mut ledger = JevTurnLedger::default();
        assert_eq!(
            ledger.hold_final_check_thought("thinking".into()),
            Some("thinking".to_owned())
        );
        assert_eq!(
            ledger.hold_final_check_signature("sig".into()),
            Some("sig".to_owned())
        );
    }

    /// A retried stream starts over, so reasoning of the dropped attempt
    /// cannot be released in front of the retry's output.
    #[test]
    fn a_restarted_stream_forgets_the_dropped_attempts_reasoning() {
        let mut ledger = JevTurnLedger::default();
        ledger.begin_final_check_hold();
        assert_eq!(ledger.hold_final_check_thought("abandoned".into()), None);
        ledger.restart_final_check_hold();
        assert_eq!(
            ledger.hold_final_check_thought("Run it again.".into()),
            None
        );
        assert_eq!(
            ledger.take_final_check_hold(),
            Some(FinalCheckHold {
                reasoning: vec![HeldReasoning::Thought("Run it again.".to_owned())],
                text: String::new(),
                after_tool_calls: false,
            })
        );
    }

    /// Compaction usually fires at the start of a turn, after the previous
    /// turn's rows were drained; it must still replay that turn's effort.
    #[test]
    fn replay_effort_is_the_last_main_requests_and_survives_the_turn() {
        use distill_sampling_types::ReasoningEffort;
        let mut ledger = JevTurnLedger::default();
        assert_eq!(
            ledger.main_replay_effort("sol", Some(ReasoningEffort::Medium)),
            Some(ReasoningEffort::Medium),
            "before any main request the configured effort is all there is"
        );
        ledger.note_main_request(Some("sol"), Some(ReasoningEffort::Low));
        let _ = ledger.take_rows();
        assert_eq!(
            ledger.main_replay_effort("sol", Some(ReasoningEffort::Medium)),
            Some(ReasoningEffort::Low),
            "the auto-chosen effort, not the configured default, is what the cache holds"
        );
        ledger.note_main_request(Some("sol"), None);
        assert_eq!(
            ledger.main_replay_effort("sol", Some(ReasoningEffort::Medium)),
            None,
            "a main request sent without effort is replayed without one"
        );
        ledger.note_main_request(Some("utility"), Some(ReasoningEffort::High));
        assert_eq!(
            ledger.main_replay_effort("sol", Some(ReasoningEffort::Medium)),
            Some(ReasoningEffort::Medium),
            "a round routed to another model says nothing about this model's cache"
        );
    }

    /// On a backend whose cache is keyed by effort, a mid-turn switch re-read
    /// the whole prompt uncached (74% full misses on ChatGPT). Later rounds of
    /// a turn keep its route; only a new turn, a model switch, a compaction or
    /// a still-small prompt lets a round choose again.
    #[test]
    fn a_turn_keeps_its_route_until_switching_is_cheap() {
        use distill_sampling_types::ReasoningEffort;
        let mode = distill_tool_types::ExecutionMode::Normal;
        let high = TurnRoute {
            model: "sol".to_owned(),
            effort: Some(ReasoningEffort::High),
        };
        let mut ledger = JevTurnLedger::default();
        assert_eq!(
            ledger.kept_turn_route(3, "sol", false, mode),
            None,
            "the turn's first round chooses"
        );
        ledger.anchor_turn_route(3, "sol", high.clone(), mode);
        assert_eq!(
            ledger.kept_turn_route(3, "sol", false, mode),
            None,
            "without a reported prompt size the round behaves as before"
        );
        ledger.note_round("sol", Some("high".to_owned()));
        ledger.add_usage(EFFORT_SWITCH_FREE_PROMPT_TOKENS - 1, 10);
        assert_eq!(
            ledger.kept_turn_route(3, "sol", false, mode),
            None,
            "a miss on a small prompt is cheap, so the round may still choose"
        );
        ledger.add_usage(80_000, 10);
        assert_eq!(
            ledger.kept_turn_route(3, "sol", false, mode),
            Some(high.clone())
        );
        assert_eq!(
            ledger.kept_turn_route(4, "sol", false, mode),
            None,
            "a new prompt turn chooses again"
        );
        assert_eq!(
            ledger.kept_turn_route(3, "luna", false, mode),
            None,
            "after a model switch the old route's cache is not this model's"
        );
        ledger.note_compaction();
        assert_eq!(
            ledger.last_main_prompt_tokens(),
            None,
            "the old prefix is not a switching cost after history changes"
        );
        assert_eq!(
            ledger.kept_turn_route(3, "sol", false, mode),
            None,
            "a compaction rewrote the prompt, so its cache is gone anyway"
        );
        ledger.anchor_turn_route(3, "sol", high, mode);
        ledger.add_usage(4_000, 10);
        let _ = ledger.take_rows();
        assert_eq!(
            ledger.kept_turn_route(3, "sol", false, mode),
            None,
            "the drain ends the turn"
        );
        assert_eq!(
            ledger.last_main_prompt_tokens(),
            Some(4_000),
            "the prompt size describes the session's cache, not the turn"
        );
    }

    #[test]
    fn usage_lands_on_the_round_it_belongs_to() {
        let mut ledger = JevTurnLedger::default();
        ledger.note_round("DeepSeek V4.1 Flash", Some("max".to_owned()));
        ledger.add_usage(1_000, 100);
        ledger.note_round("Qwen3.8 27B (local oMLX)", None);
        ledger.add_usage(200, 20);
        // The same pair again (a retry) bumps the count, not the row count.
        ledger.note_round("DeepSeek V4.1 Flash", Some("max".to_owned()));
        ledger.add_usage(500, 50);

        let rows = ledger.take_rows();
        assert_eq!(rows.len(), 2);
        let cloud = rows
            .iter()
            .find(|row| row.model.starts_with("DeepSeek"))
            .expect("cloud row");
        assert_eq!(cloud.requests, 2);
        assert_eq!(cloud.input_tokens, 1_500);
        assert_eq!(cloud.output_tokens, 150);
        let local = rows
            .iter()
            .find(|row| row.model.starts_with("Qwen"))
            .expect("local row");
        assert_eq!(local.requests, 1);
        assert_eq!(local.effort, None);
        assert_eq!(local.tokens(), 220);
        assert!(ledger.window_start().is_none(), "the drain resets the turn");
        assert!(ledger.take_rows().is_empty());
    }

    /// The level the decision chose is reported for exactly one round.
    #[test]
    fn the_chosen_level_labels_one_round() {
        let mut ledger = JevTurnLedger::default();
        assert_eq!(ledger.take_pending_effort_label(), None);
        ledger.set_pending_effort_label("medium");
        assert_eq!(
            ledger.take_pending_effort_label().as_deref(),
            Some("medium")
        );
        assert_eq!(
            ledger.take_pending_effort_label(),
            None,
            "the next round reports its own effort"
        );
    }

    #[test]
    fn review_escalation_expires_after_one_call_and_cannot_stack() {
        use distill_sampling_types::ReasoningEffort as E;
        let mut ledger = JevTurnLedger::default();
        assert!(ledger.raise_effort_floor("high", E::High));
        assert!(!ledger.raise_effort_floor("max", E::Max));
        assert_eq!(ledger.take_effort_floor(), Some(("high".into(), E::High)));
        assert!(ledger.take_effort_floor().is_none());
        assert!(!ledger.raise_effort_floor("max", E::Max));
        ledger.take_rows();
        assert!(ledger.raise_effort_floor("medium", E::Medium));
    }

    /// A routed round hands its model id to the request exactly once.
    /// Reasoning a tier model minted stays in live history after the turn
    /// drains, so the flag must outlive the turn and clear only when a
    /// compaction rewrites that history.
    #[test]
    fn foreign_reasoning_flag_survives_the_turn_and_clears_on_compaction() {
        let mut ledger = JevTurnLedger::default();
        ledger.tier_route_touched = true;
        ledger.tier_route_slug = Some("worker".to_owned());
        ledger.invalidate_cached_prompt();
        assert!(
            ledger.tier_route_touched,
            "a tool-list change does not rewrite foreign reasoning"
        );
        let _ = ledger.take_rows();
        assert!(
            ledger.tier_route_touched,
            "next turn's history still holds it"
        );
        assert_eq!(ledger.tier_route_slug, None, "the kept route is per turn");
        ledger.note_compaction();
        assert!(!ledger.tier_route_touched);
    }

    #[test]
    fn the_pending_route_is_consumed_once() {
        let mut ledger = JevTurnLedger::default();
        assert_eq!(ledger.take_pending_route(), None);
        ledger.set_pending_route("Qwen3.8-27B-4bit");
        assert_eq!(
            ledger.take_pending_route(),
            Some(("Qwen3.8-27B-4bit".to_owned(), false))
        );
        assert_eq!(
            ledger.take_pending_route(),
            None,
            "the next round must not inherit the route"
        );
    }

    #[test]
    fn local_route_keeps_its_payload_kind_separate_from_model_selection() {
        let mut ledger = JevTurnLedger::default();
        ledger.set_pending_local_route("local-model");
        assert_eq!(
            ledger.take_pending_route(),
            Some(("local-model".to_owned(), true))
        );
        ledger.set_pending_route("worker-model");
        assert_eq!(
            ledger.take_pending_route(),
            Some(("worker-model".to_owned(), false))
        );
    }

    #[test]
    fn rows_come_back_biggest_first_and_orphan_usage_is_ignored() {
        let mut ledger = JevTurnLedger::default();
        // Usage before any round is noted: never guessed at.
        ledger.add_usage(9_999, 9_999);
        ledger.note_round("small", None);
        ledger.add_usage(10, 1);
        ledger.note_round("big", Some("max".to_owned()));
        ledger.add_usage(5_000, 500);

        let rows = ledger.take_rows();
        assert_eq!(rows.first().map(|row| row.model.as_str()), Some("big"));
        assert_eq!(rows.last().map(|row| row.model.as_str()), Some("small"));
        assert_eq!(
            rows.iter().map(LedgerRow::tokens).sum::<u64>(),
            5_511,
            "the orphan usage stayed out"
        );
        assert!(
            ledger.window_start().is_none(),
            "the drain closes the turn's window"
        );
        ledger.note_round("next turn", None);
        assert!(
            ledger.window_start().is_some(),
            "the next turn re-arms the window"
        );
    }
}
