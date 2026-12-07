//! Feature gating for every Jev lever (plan §1.6/I-1: **default OFF**).
//!
//! `enabled` is the master switch: with it off, [`super::JevRuntime::from_flags`]
//! returns `None` and no client — therefore no connection — is ever built. The
//! per-lever switches are independent so a lever whose evaluation gate fails can
//! stay off while the others ship (criterion 5 of the implementation goal).

/// Whether the Jev decision path can act in this process: the path is enabled,
/// the caller is not in shadow, and a credential is resolvable. The TUI badge
/// reads this; it never carries the credential itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JevStatus {
    pub enabled: bool,
    pub shadow: bool,
    pub credential_present: bool,
}

impl JevStatus {
    /// True when Jev can actually decide or block something right now.
    pub const fn active(&self) -> bool {
        self.enabled && self.credential_present
    }

    /// Short label for the prompt footer: `jev`, `jev·shadow`, `jev:no-key`
    /// (enabled, no credential), or `jev:off` (disabled).
    pub const fn label(&self) -> &'static str {
        if !self.enabled {
            "jev:off"
        } else if !self.credential_present {
            "jev:no-key"
        } else if self.shadow {
            "jev·shadow"
        } else {
            "jev"
        }
    }
}

impl JevFlags {
    /// Projects the flags plus credential presence into the display status.
    pub const fn status(&self, credential_present: bool) -> JevStatus {
        JevStatus {
            enabled: self.enabled,
            shadow: self.shadow,
            credential_present,
        }
    }
}

/// Explicit per-lever switches coming from configuration. `None` means "not
/// configured", which resolves to the harness default (see
/// [`JevFlags::harness_default`]) rather than to off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JevLadderOverlay {
    /// E10 — run the deterministic crushers on a large tool result.
    pub e_crushers: Option<bool>,
    /// E12 — keep only the payload chunks the task still needs.
    pub e_retention: Option<bool>,
    /// E2 — extract by importance (errors, file:line, paths, last lines) with an elided middle.
    pub e_importance: Option<bool>,
    /// E3 — compress a large tool result with the utility model, storing the original first.
    pub e_cheap_compress: Option<bool>,
    /// E5 — run the registered utility task the payload's command and shape call
    /// for, and use its answer only if the task's own guard accepts it.
    /// E4 — serve a repeated read as a pointer to the bytes already sent.
    pub e_read_reuse: Option<bool>,
    /// E6 — run a fresh `explore` child's rounds on the utility model, falling
    /// back to the child's own model on any failed request.
    pub e_cheap_agent: Option<bool>,
    /// E9 — send only the standing-prompt blocks this turn needs.
    pub e_prompt_blocks: Option<bool>,
    /// E8 — stop calling a lane for the rest of the turn after repeated failures.
    pub p1_tool_family: Option<bool>,
    pub p2_read_shortlist: Option<bool>,
    pub p3_compaction_recorte: Option<bool>,
    pub p6_skill_suggestion: Option<bool>,
    /// A1: rank candidate files before reading them.
    pub a1_file_to_edit: Option<bool>,
    /// A3: keep only the log/test lines that explain a failure.
    /// A4: rank search results before fetching them.
    pub a4_web_results: Option<bool>,
    /// A5: rank memory candidates before injecting them.
    pub a5_memory_rank: Option<bool>,
    /// A6: pick which test to run for a change.
    pub a6_test_to_run: Option<bool>,
    /// B1: classify the turn's intent and complexity.
    pub b1_intent_routing: Option<bool>,
    /// B2: model-tier choice; the caller restricts it to automatic effort mode.
    pub b2_model_tier: Option<bool>,
    /// B2 (auto): the per-model-call effort the user opts into with `/effort auto`.
    pub b2_micro_effort: Option<bool>,
    /// B2 (tier): UltraSave/UltraFast pick among the user's main, worker and utility models per round.
    pub b2_execution_tier: Option<bool>,
    /// B2 (local): retired whole-round routing to the utility model.
    pub b2_local_model: Option<bool>,
    /// B3: pick an existing agent definition for the task.
    pub b3_subagent_type: Option<bool>,
    /// B6: hint that delegating is worth it (never spawns).
    pub b6_delegation_hint: Option<bool>,
    /// C1: detect that requested work is still unfinished.
    pub c1_premature_stop: Option<bool>,
    /// C2: classify a failure and whether the fix is in user code.
    /// C3: refuse to call work complete while something is missing.
    pub c3_completion_check: Option<bool>,
    /// C4: flag a risky diff for confirmation (advisory).
    pub c4_diff_risk: Option<bool>,
    /// C5: order errors by importance.
    pub c5_error_priority: Option<bool>,
    /// C6: screen tool output for instruction-like text; off until its cost is measured.
    pub c6_injection_screen: Option<bool>,
    /// C7: label the change type for release notes.
    /// D2: drop a large inert tool output from the context.
    pub d2_big_output_retention: Option<bool>,
    /// D3: re-inject only still-relevant chunks after compaction.
    pub d3_post_compaction: Option<bool>,
    pub d4_compaction_timing: Option<bool>,
    pub d5_memory_capture_gate: Option<bool>,
    /// D6: evict old large tool output from the retained history in batches.
    pub d6_history_eviction: Option<bool>,
    /// D6 also in warm batches that pay for their cache break.
    pub d6_warm_batches: Option<bool>,
    pub b7_subagent_model: Option<bool>,
    /// B8: Auto execution mode picks Normal/UltraFast/UltraCode/UltraSave per request.
    pub b8_execution_mode: Option<bool>,
    /// B8 under Auto: keep the full tools array once it went out, whatever mode is picked.
    pub b8_stable_tools: Option<bool>,
    /// B8 mid-turn review: no return to a left mode without a new failure, and a short hold.
    pub b8_review_hygiene: Option<bool>,
    /// F1: label a quick next human message as reporting the previous result wrong or incomplete.
    pub f1_followup_label: Option<bool>,
    /// B8: the mode question judges the request with contrastive criteria.
    pub b8_criteria_v2: Option<bool>,
    /// B8 mid-turn review: inside a request the mode only moves up.
    pub b8_up_only: Option<bool>,
    /// B2: effort and tier come from the step battery (step kind + costly)
    /// and the policy tables, one request per round for both.
    pub b2_step_battery: Option<bool>,
    /// B6: the delegation hint is asked on every new request when a worker is
    /// set, from the work shape, instead of riding the tool-family request.
    pub b6_work_shape: Option<bool>,
    /// B7: a fresh `explore` child whose assignment is plain reading runs on
    /// the utility model, by one decision per child.
    pub b7_utility_children: Option<bool>,
    /// A reminder after rounds that each spend long reasoning on a small check.
    pub e_planning_churn: Option<bool>,
}

/// Resolves one boolean switch: an explicit value from any trusted layer wins
/// (first config, then the environment); with neither, the harness default.
pub const fn resolve_switch(config: Option<bool>, env: Option<bool>, default: bool) -> bool {
    match (config, env) {
        (Some(value), _) => value,
        (None, Some(value)) => value,
        (None, None) => default,
    }
}

impl JevFlags {
    /// The harness policy default: saving paths on, redundant hints off.
    ///
    /// This is the owner's explicit override of the plan's invariant I-1 (which
    /// required default OFF). The kill switch stays intact: `[jev] enabled = false`
    /// or `GROK_JEV=0` disables everything, and [`JevFlags::default`] remains the
    /// inert all-off value used by tests and by "no policy configured" call sites.
    pub const fn harness_default() -> Self {
        Self {
            enabled: true,
            shadow: false,
            p1_tool_family: true,
            // Opt-in: it paid a Jev call per qualifying document read and
            // narrowed none, so the call bought nothing.
            p2_read_shortlist: false,
            p3_compaction_recorte: true,
            p6_skill_suggestion: true,
            a1_file_to_edit: true,
            a4_web_results: true,
            a5_memory_rank: true,
            a6_test_to_run: true,
            b1_intent_routing: true,
            b2_model_tier: true,
            b2_micro_effort: true,
            b2_execution_tier: true,
            // Nothing routes a whole main round to the utility any more: a
            // round on another model replays the history uncached.
            b2_local_model: false,
            b3_subagent_type: true,
            b6_delegation_hint: true,
            c1_premature_stop: true,
            c3_completion_check: true,
            c4_diff_risk: true,
            c5_error_priority: true,
            c6_injection_screen: false,
            e_crushers: true,
            e_retention: false,
            e_importance: true,
            e_cheap_compress: true,
            e_read_reuse: true,
            // Opt-in until utility explore reports are measured against the
            // worker's.
            e_cheap_agent: false,
            e_prompt_blocks: false,
            // Measured: it asks at ingest, judging a 4 KB+ output by its first
            // 1,200 characters before the model has read it, and kept every
            // output it judged (74 keep, 0 drop) while paying a Jev call each.
            d2_big_output_retention: false,
            d3_post_compaction: true,
            d4_compaction_timing: true,
            d5_memory_capture_gate: true,
            d6_history_eviction: true,
            // Rewriting sent history on a warm cache waits until the
            // history_batch / history_reread counts show it pays.
            d6_warm_batches: false,
            b7_subagent_model: true,
            b8_execution_mode: true,
            // On by the owner's decision, not benchmarked: an Auto A/B has not
            // measured rounds per task with the full tools array in lean modes.
            // `[jev.ladder] b8_stable_tools = false` turns it off.
            b8_stable_tools: true,
            // On, not benchmarked against Auto without the review rules.
            // `[jev.ladder] b8_review_hygiene = false` turns it off.
            b8_review_hygiene: true,
            // On, not benchmarked: it adds a question to the turn-start request
            // and its label is only recorded, never acted on.
            // `[jev.ladder] f1_followup_label = false` turns it off.
            f1_followup_label: true,
            // On by the owner's choice before any replay, shadow or Auto A/B;
            // `false` restores the first wording and the free review.
            b8_criteria_v2: true,
            b8_up_only: true,
            // On by the owner's rule for new efficiency work; measured only on
            // the labelled sets in scripts/benchmarks/jev-decisions (55 of 56
            // states on Jev 1.14 against 45 for the effort `choice`), never in
            // a paired benchmark. `false` restores the effort `choice` and
            // the tier `choice`.
            b2_step_battery: true,
            // On, same evidence (12/12 on the labelled requests); `false`
            // restores the two-noul hint on the tool-family request.
            b6_work_shape: true,
            // On, same evidence (8/8 on labelled assignments); utility
            // reports are not measured against the worker's yet. Asks only
            // when the utility is a catalog model.
            b7_utility_children: true,
            // On: in the Paris, 1888 runs of 2026-11-17, 121 of 162 rounds
            // over 20k output tokens re-planned the work and then ran one
            // small check. No Jev call; `false` turns the reminder off.
            e_planning_churn: true,
        }
    }

    /// Overlays explicit switches on top of a base (normally
    /// [`JevFlags::harness_default`]). `config_enabled` / `env_enabled` are the
    /// two trusted tiers for the master switch; every lever is ANDed with it, so
    /// disabling the master switch disables each lever regardless of its own key.
    pub const fn overlaid(
        mut self,
        config_enabled: Option<bool>,
        env_enabled: Option<bool>,
        shadow: Option<bool>,
        ladder: JevLadderOverlay,
    ) -> Self {
        self.enabled = resolve_switch(config_enabled, env_enabled, self.enabled);
        self.shadow = resolve_switch(shadow, None, self.shadow);
        self.p1_tool_family =
            self.enabled && resolve_switch(ladder.p1_tool_family, None, self.p1_tool_family);
        self.p2_read_shortlist =
            self.enabled && resolve_switch(ladder.p2_read_shortlist, None, self.p2_read_shortlist);
        self.p3_compaction_recorte = self.enabled
            && resolve_switch(
                ladder.p3_compaction_recorte,
                None,
                self.p3_compaction_recorte,
            );
        self.p6_skill_suggestion = self.enabled
            && resolve_switch(ladder.p6_skill_suggestion, None, self.p6_skill_suggestion);
        self.e_crushers = self.enabled && resolve_switch(ladder.e_crushers, None, self.e_crushers);
        self.e_retention =
            self.enabled && resolve_switch(ladder.e_retention, None, self.e_retention);
        self.e_importance =
            self.enabled && resolve_switch(ladder.e_importance, None, self.e_importance);
        self.e_cheap_compress =
            self.enabled && resolve_switch(ladder.e_cheap_compress, None, self.e_cheap_compress);
        self.e_read_reuse =
            self.enabled && resolve_switch(ladder.e_read_reuse, None, self.e_read_reuse);
        self.e_cheap_agent =
            self.enabled && resolve_switch(ladder.e_cheap_agent, None, self.e_cheap_agent);
        self.e_prompt_blocks =
            self.enabled && resolve_switch(ladder.e_prompt_blocks, None, self.e_prompt_blocks);
        self.a1_file_to_edit =
            self.enabled && resolve_switch(ladder.a1_file_to_edit, None, self.a1_file_to_edit);
        self.a4_web_results =
            self.enabled && resolve_switch(ladder.a4_web_results, None, self.a4_web_results);
        self.a5_memory_rank =
            self.enabled && resolve_switch(ladder.a5_memory_rank, None, self.a5_memory_rank);
        self.a6_test_to_run =
            self.enabled && resolve_switch(ladder.a6_test_to_run, None, self.a6_test_to_run);
        self.b1_intent_routing =
            self.enabled && resolve_switch(ladder.b1_intent_routing, None, self.b1_intent_routing);
        self.b2_model_tier =
            self.enabled && resolve_switch(ladder.b2_model_tier, None, self.b2_model_tier);
        self.b2_micro_effort =
            self.enabled && resolve_switch(ladder.b2_micro_effort, None, self.b2_micro_effort);
        self.b2_execution_tier =
            self.enabled && resolve_switch(ladder.b2_execution_tier, None, self.b2_execution_tier);
        self.b2_local_model =
            self.enabled && resolve_switch(ladder.b2_local_model, None, self.b2_local_model);
        self.b3_subagent_type =
            self.enabled && resolve_switch(ladder.b3_subagent_type, None, self.b3_subagent_type);
        self.b6_delegation_hint = self.enabled
            && resolve_switch(ladder.b6_delegation_hint, None, self.b6_delegation_hint);
        self.c1_premature_stop =
            self.enabled && resolve_switch(ladder.c1_premature_stop, None, self.c1_premature_stop);
        self.c3_completion_check = self.enabled
            && resolve_switch(ladder.c3_completion_check, None, self.c3_completion_check);
        self.c4_diff_risk =
            self.enabled && resolve_switch(ladder.c4_diff_risk, None, self.c4_diff_risk);
        self.c5_error_priority =
            self.enabled && resolve_switch(ladder.c5_error_priority, None, self.c5_error_priority);
        self.c6_injection_screen = self.enabled
            && resolve_switch(ladder.c6_injection_screen, None, self.c6_injection_screen);
        self.d2_big_output_retention = self.enabled
            && resolve_switch(
                ladder.d2_big_output_retention,
                None,
                self.d2_big_output_retention,
            );
        self.d3_post_compaction = self.enabled
            && resolve_switch(ladder.d3_post_compaction, None, self.d3_post_compaction);
        self.d4_compaction_timing = self.enabled
            && resolve_switch(ladder.d4_compaction_timing, None, self.d4_compaction_timing);
        self.d5_memory_capture_gate = self.enabled
            && resolve_switch(
                ladder.d5_memory_capture_gate,
                None,
                self.d5_memory_capture_gate,
            );
        self.d6_history_eviction = self.enabled
            && resolve_switch(ladder.d6_history_eviction, None, self.d6_history_eviction);
        self.d6_warm_batches = self.d6_history_eviction
            && resolve_switch(ladder.d6_warm_batches, None, self.d6_warm_batches);
        self.b7_subagent_model =
            self.enabled && resolve_switch(ladder.b7_subagent_model, None, self.b7_subagent_model);
        self.b8_execution_mode =
            self.enabled && resolve_switch(ladder.b8_execution_mode, None, self.b8_execution_mode);
        self.b8_stable_tools = self.b8_execution_mode
            && resolve_switch(ladder.b8_stable_tools, None, self.b8_stable_tools);
        self.b8_review_hygiene = self.b8_execution_mode
            && resolve_switch(ladder.b8_review_hygiene, None, self.b8_review_hygiene);
        self.f1_followup_label =
            self.enabled && resolve_switch(ladder.f1_followup_label, None, self.f1_followup_label);
        self.b8_criteria_v2 = self.b8_execution_mode
            && resolve_switch(ladder.b8_criteria_v2, None, self.b8_criteria_v2);
        self.b8_up_only =
            self.b8_execution_mode && resolve_switch(ladder.b8_up_only, None, self.b8_up_only);
        self.b2_step_battery =
            self.enabled && resolve_switch(ladder.b2_step_battery, None, self.b2_step_battery);
        self.b6_work_shape = self.b6_delegation_hint
            && resolve_switch(ladder.b6_work_shape, None, self.b6_work_shape);
        self.b7_utility_children = self.b7_subagent_model
            && resolve_switch(ladder.b7_utility_children, None, self.b7_utility_children);
        self.e_planning_churn =
            self.enabled && resolve_switch(ladder.e_planning_churn, None, self.e_planning_churn);
        self
    }
}

/// Every Jev lever, all disabled by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JevFlags {
    /// Master switch. Off ⇒ no client is constructed anywhere.
    pub enabled: bool,
    /// Compute and record optimization decisions without applying them.
    pub shadow: bool,
    /// E10 — run the deterministic crushers on a large tool result.
    pub e_crushers: bool,
    /// E12 — keep only the payload chunks the task still needs, asked of the
    /// decision layer one question per chunk.
    pub e_retention: bool,
    /// E2 — extract by importance (errors, file:line, paths, last lines) with an elided middle.
    pub e_importance: bool,
    /// E3 — compress a large tool result with the cheap model, storing the original first.
    pub e_cheap_compress: bool,
    /// E5 — run a registered cheap task (classify/extract/digest) on a tool result and use its answer.
    /// E4 — serve a repeated read as a pointer to the bytes already sent.
    pub e_read_reuse: bool,
    /// E6 — run a fresh `explore` child's rounds on the utility model, falling
    /// back to the child's own model on any failed request.
    pub e_cheap_agent: bool,
    /// E9 — send only the standing-prompt blocks this turn needs.
    pub e_prompt_blocks: bool,
    /// E8 — stop calling a lane for the rest of the turn after repeated failures.
    /// P1 — prune the per-turn tool set by family.
    pub p1_tool_family: bool,
    /// P2 — pick line/segment windows instead of whole files.
    pub p2_read_shortlist: bool,
    /// P3 — decide which segments the compactor must see.
    pub p3_compaction_recorte: bool,
    /// P6 — pick which announced skill matters for this turn.
    pub p6_skill_suggestion: bool,
    /// A1: rank candidate files before reading them.
    pub a1_file_to_edit: bool,
    /// A3: keep only the log/test lines that explain a failure.
    /// A4: rank search results before fetching them.
    pub a4_web_results: bool,
    /// A5: rank memory candidates before injecting them.
    pub a5_memory_rank: bool,
    /// A6: pick which test to run for a change.
    pub a6_test_to_run: bool,
    /// B1: classify the turn's intent and complexity.
    pub b1_intent_routing: bool,
    /// B2: model-tier choice; the caller restricts it to automatic effort mode.
    pub b2_model_tier: bool,
    /// B2 (auto): pick the effort for every model call (only runs in auto mode).
    pub b2_micro_effort: bool,
    /// B2 (tier): per-round choice among the user's main, worker and utility models in Ultra modes.
    pub b2_execution_tier: bool,
    /// B2 (local): retired whole-round routing to the utility model; nothing
    /// reads it, and it defaults off.
    pub b2_local_model: bool,
    /// B3: pick an existing agent definition for the task.
    pub b3_subagent_type: bool,
    /// B6: hint that delegating is worth it (never spawns).
    pub b6_delegation_hint: bool,
    /// C1: detect that requested work is still unfinished.
    pub c1_premature_stop: bool,
    /// C2: classify a failure and whether the fix is in user code.
    /// C3: refuse to call work complete while something is missing.
    pub c3_completion_check: bool,
    /// C4: flag a risky diff for confirmation (advisory).
    pub c4_diff_risk: bool,
    /// C5: order errors by importance.
    pub c5_error_priority: bool,
    /// C6: screen tool output for instruction-like text; off until its cost is measured.
    pub c6_injection_screen: bool,
    /// C7: label the change type for release notes.
    /// D2: drop a large inert tool output from the context.
    pub d2_big_output_retention: bool,
    /// D3: re-inject only still-relevant chunks after compaction.
    pub d3_post_compaction: bool,
    pub d4_compaction_timing: bool,
    pub d5_memory_capture_gate: bool,
    /// D6: evict old large tool output from the retained history in batches.
    pub d6_history_eviction: bool,
    /// D6 also in warm batches that pay for their cache break (off by
    /// default: it rewrites sent history on a warm cache).
    pub d6_warm_batches: bool,
    pub b7_subagent_model: bool,
    /// B8: Auto execution mode picks the session's effective mode.
    pub b8_execution_mode: bool,
    /// B8: under Auto, the tools array never shrinks once the full list was
    /// sent, so a lean pick does not re-read the prompt uncached.
    pub b8_stable_tools: bool,
    /// B8: on a large prompt, Auto's per-round review neither returns to a
    /// mode left this request without a new failure nor switches again
    /// within a short dwell.
    pub b8_review_hygiene: bool,
    /// F1: a human message within ten minutes of the previous turn's end
    /// also asks whether it reports that result as wrong or incomplete; the
    /// label is recorded and never acted on.
    pub f1_followup_label: bool,
    /// B8: the mode question describes each option by what it is for, what it
    /// is not for and example requests, and judges the whole request.
    pub b8_criteria_v2: bool,
    /// B8: inside a request Auto's mode only moves up; a leaner pick waits
    /// for the next request.
    pub b8_up_only: bool,
    /// B2: effort and tier from the step battery and the policy tables.
    pub b2_step_battery: bool,
    /// B6: the delegation hint from the work shape, on every new request.
    pub b6_work_shape: bool,
    /// B7: reading-only `explore` children run on the utility model.
    pub b7_utility_children: bool,
    /// A reminder after rounds that each spend long reasoning on a small check.
    pub e_planning_churn: bool,
}

impl JevFlags {
    /// Explicit all-off, for call sites that want to be obvious about it.
    pub const fn off() -> Self {
        Self {
            enabled: false,
            shadow: false,
            p1_tool_family: false,
            p2_read_shortlist: false,
            p3_compaction_recorte: false,
            p6_skill_suggestion: false,
            a1_file_to_edit: false,
            a4_web_results: false,
            a5_memory_rank: false,
            a6_test_to_run: false,
            b1_intent_routing: false,
            b2_model_tier: false,
            b2_micro_effort: false,
            b2_execution_tier: false,
            b2_local_model: false,
            b3_subagent_type: false,
            b6_delegation_hint: false,
            c1_premature_stop: false,
            c3_completion_check: false,
            c4_diff_risk: false,
            c5_error_priority: false,
            c6_injection_screen: false,
            d2_big_output_retention: false,
            e_crushers: false,
            e_retention: false,
            e_importance: false,
            e_cheap_compress: false,
            e_read_reuse: false,
            e_cheap_agent: false,
            e_prompt_blocks: false,
            d3_post_compaction: false,
            d4_compaction_timing: false,
            d5_memory_capture_gate: false,
            d6_history_eviction: false,
            d6_warm_batches: false,
            b7_subagent_model: false,
            b8_execution_mode: false,
            b8_stable_tools: false,
            b8_review_hygiene: false,
            f1_followup_label: false,
            b8_criteria_v2: false,
            b8_up_only: false,
            b2_step_battery: false,
            b6_work_shape: false,
            b7_utility_children: false,
            e_planning_churn: false,
        }
    }

    /// Master switch ON, every lever ON, not in shadow — the harness policy
    /// default (`[jev]` unset, `GROK_JEV` unset).
    pub const fn all_levers_for_tests() -> Self {
        Self::harness_default()
    }

    /// True when nothing is enabled: the "provably inert" state.
    pub const fn is_off(&self) -> bool {
        !self.enabled
            && !self.shadow
            && !self.p1_tool_family
            && !self.p2_read_shortlist
            && !self.p3_compaction_recorte
            && !self.p6_skill_suggestion
    }

    /// True when any lever is enabled (used to skip building a client at all).
    pub const fn any(&self) -> bool {
        self.enabled
            || self.shadow
            || self.p1_tool_family
            || self.p2_read_shortlist
            || self.p3_compaction_recorte
            || self.p6_skill_suggestion
    }

    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub const fn with_shadow(mut self, shadow: bool) -> Self {
        self.shadow = shadow;
        self
    }

    pub const fn with_p1_tool_family(mut self, on: bool) -> Self {
        self.p1_tool_family = on;
        self
    }

    pub const fn with_p2_read_shortlist(mut self, on: bool) -> Self {
        self.p2_read_shortlist = on;
        self
    }

    pub const fn with_p3_compaction_recorte(mut self, on: bool) -> Self {
        self.p3_compaction_recorte = on;
        self
    }

    pub const fn with_p6_skill_suggestion(mut self, on: bool) -> Self {
        self.p6_skill_suggestion = on;
        self
    }

    /// Whether a given lever may run at all (master switch AND its own switch).
    pub const fn lever_active(&self, lever: JevLever) -> bool {
        if !self.enabled {
            return false;
        }
        match lever {
            JevLever::ECrushers => self.e_crushers,
            JevLever::ERetention => self.e_retention,
            JevLever::EImportance => self.e_importance,
            JevLever::ECheapCompress => self.e_cheap_compress,
            JevLever::EReadReuse => self.e_read_reuse,
            JevLever::ECheapAgent => self.e_cheap_agent,
            JevLever::EPromptBlocks => self.e_prompt_blocks,
            JevLever::P1ToolFamily => self.p1_tool_family,
            JevLever::P2ReadShortlist => self.p2_read_shortlist,
            JevLever::P3CompactionRecorte => self.p3_compaction_recorte,
            JevLever::P6SkillSuggestion => self.p6_skill_suggestion,
            JevLever::A1FileToEdit => self.a1_file_to_edit,
            JevLever::A4WebResults => self.a4_web_results,
            JevLever::A5MemoryRank => self.a5_memory_rank,
            JevLever::A6TestToRun => self.a6_test_to_run,
            JevLever::B1IntentRouting => self.b1_intent_routing,
            JevLever::B2ModelTier => self.b2_model_tier,
            JevLever::B2MicroEffort => self.b2_micro_effort,
            JevLever::B2ExecutionTier => self.b2_execution_tier,
            JevLever::B2LocalModel => self.b2_local_model,
            JevLever::B3SubagentType => self.b3_subagent_type,
            JevLever::B6DelegationHint => self.b6_delegation_hint,
            JevLever::C1PrematureStop => self.c1_premature_stop,
            JevLever::C3CompletionCheck => self.c3_completion_check,
            JevLever::C4DiffRisk => self.c4_diff_risk,
            JevLever::C5ErrorPriority => self.c5_error_priority,
            JevLever::C6InjectionScreen => self.c6_injection_screen,
            JevLever::D2BigOutputRetention => self.d2_big_output_retention,
            JevLever::D3PostCompaction => self.d3_post_compaction,
            JevLever::D4CompactionTiming => self.d4_compaction_timing,
            JevLever::D5MemoryCaptureGate => self.d5_memory_capture_gate,
            JevLever::D6HistoryEviction => self.d6_history_eviction,
            JevLever::B7SubagentModel => self.b7_subagent_model,
            JevLever::B8ExecutionMode => self.b8_execution_mode,
            JevLever::B8StableTools => self.b8_stable_tools,
            JevLever::B8ReviewHygiene => self.b8_review_hygiene,
            // Harness-internal: names the escalation ratchet's rows and asks
            // Jev nothing, so there is no flag to switch it on.
            JevLever::Escalation => false,
            JevLever::F1FollowupLabel => self.f1_followup_label,
            JevLever::B8CriteriaV2 => self.b8_criteria_v2,
            JevLever::B8UpOnly => self.b8_up_only,
            JevLever::B2StepBattery => self.b2_step_battery,
            // Refinements of B6 and B7: off with their parent lever.
            JevLever::B6WorkShape => self.b6_delegation_hint && self.b6_work_shape,
            JevLever::B7UtilityChildren => self.b7_subagent_model && self.b7_utility_children,
            JevLever::EPlanningChurn => self.e_planning_churn,
        }
    }

    /// Whether a lever's questions may join a request: every active lever,
    /// plus B6, which runs in shadow whenever the master switch is on — asked
    /// and recorded, while its own flag only gates the hint it adds.
    pub const fn lever_asks(&self, lever: JevLever) -> bool {
        self.lever_active(lever) || (self.enabled && matches!(lever, JevLever::B6DelegationHint))
    }
}

/// Addressable levers, so tests and telemetry can name one without a bool soup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JevLever {
    ECrushers,
    ERetention,
    EImportance,
    ECheapCompress,
    EReadReuse,
    ECheapAgent,
    EPromptBlocks,
    P1ToolFamily,
    P2ReadShortlist,
    P3CompactionRecorte,
    P6SkillSuggestion,
    A1FileToEdit,
    A4WebResults,
    A5MemoryRank,
    A6TestToRun,
    B1IntentRouting,
    B2ModelTier,
    B2MicroEffort,
    B2ExecutionTier,
    B2LocalModel,
    B3SubagentType,
    B6DelegationHint,
    B7SubagentModel,
    B8ExecutionMode,
    B8StableTools,
    B8ReviewHygiene,
    C1PrematureStop,
    C3CompletionCheck,
    C4DiffRisk,
    C5ErrorPriority,
    C6InjectionScreen,
    D2BigOutputRetention,
    D3PostCompaction,
    D4CompactionTiming,
    D5MemoryCaptureGate,
    D6HistoryEviction,
    /// The escalation ratchet's deterministic rows (`[modes] escalation`).
    Escalation,
    F1FollowupLabel,
    B8CriteriaV2,
    B8UpOnly,
    B2StepBattery,
    B6WorkShape,
    B7UtilityChildren,
    EPlanningChurn,
}

impl JevLever {
    /// Telemetry/log label for this lever.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ECrushers => "e_crushers",
            Self::ERetention => "e_retention",
            Self::EImportance => "e_importance",
            Self::ECheapCompress => "e_cheap_compress",
            Self::EReadReuse => "e_read_reuse",
            Self::ECheapAgent => "e_cheap_agent",
            Self::EPromptBlocks => "e_prompt_blocks",
            Self::P1ToolFamily => "p1_tool_family",
            Self::P2ReadShortlist => "p2_read_shortlist",
            Self::P3CompactionRecorte => "p3_compaction_recorte",
            Self::P6SkillSuggestion => "p6_skill_suggestion",
            Self::A1FileToEdit => "a1_file_to_edit",
            Self::A4WebResults => "a4_web_results",
            Self::A5MemoryRank => "a5_memory_rank",
            Self::A6TestToRun => "a6_test_to_run",
            Self::B1IntentRouting => "b1_intent_routing",
            Self::B2ModelTier => "b2_model_tier",
            Self::B2MicroEffort => "b2_micro_effort",
            Self::B2ExecutionTier => "b2_execution_tier",
            Self::B2LocalModel => "b2_local_model",
            Self::B3SubagentType => "b3_subagent_type",
            Self::B6DelegationHint => "b6_delegation_hint",
            Self::B7SubagentModel => "b7_subagent_model",
            Self::B8ExecutionMode => "b8_execution_mode",
            Self::B8StableTools => "b8_stable_tools",
            Self::B8ReviewHygiene => "b8_review_hygiene",
            Self::C1PrematureStop => "c1_premature_stop",
            Self::C3CompletionCheck => "c3_completion_check",
            Self::C4DiffRisk => "c4_diff_risk",
            Self::C5ErrorPriority => "c5_error_priority",
            Self::C6InjectionScreen => "c6_injection_screen",
            Self::D2BigOutputRetention => "d2_big_output_retention",
            Self::D3PostCompaction => "d3_post_compaction",
            Self::D4CompactionTiming => "d4_compaction_timing",
            Self::D5MemoryCaptureGate => "d5_memory_capture_gate",
            Self::D6HistoryEviction => "d6_history_eviction",
            Self::Escalation => "escalation",
            Self::F1FollowupLabel => "f1_followup_label",
            Self::B8CriteriaV2 => "b8_criteria_v2",
            Self::B8UpOnly => "b8_up_only",
            Self::B2StepBattery => "b2_step_battery",
            Self::B6WorkShape => "b6_work_shape",
            Self::B7UtilityChildren => "b7_utility_children",
            Self::EPlanningChurn => "e_planning_churn",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_provably_off() {
        let flags = JevFlags::default();
        assert!(flags.is_off());
        assert!(!flags.any());
        for lever in [
            JevLever::P1ToolFamily,
            JevLever::P2ReadShortlist,
            JevLever::P3CompactionRecorte,
            JevLever::P6SkillSuggestion,
            JevLever::A1FileToEdit,
            JevLever::A4WebResults,
            JevLever::A5MemoryRank,
            JevLever::A6TestToRun,
            JevLever::B1IntentRouting,
            JevLever::B2ModelTier,
            JevLever::B3SubagentType,
            JevLever::B6DelegationHint,
            JevLever::C1PrematureStop,
            JevLever::C3CompletionCheck,
            JevLever::C4DiffRisk,
            JevLever::C5ErrorPriority,
            JevLever::C6InjectionScreen,
            JevLever::D2BigOutputRetention,
            JevLever::D3PostCompaction,
            JevLever::D5MemoryCaptureGate,
            JevLever::D6HistoryEviction,
            JevLever::B7SubagentModel,
        ] {
            assert!(!flags.lever_active(lever), "{} must be off", lever.as_str());
        }
    }

    #[test]
    fn a_lever_requires_the_master_switch() {
        let mut flags = JevFlags::default();
        flags.p1_tool_family = true;
        assert!(!flags.lever_active(JevLever::P1ToolFamily));
        let flags = flags.with_enabled(true);
        assert!(flags.lever_active(JevLever::P1ToolFamily));
        assert!(!flags.lever_active(JevLever::P2ReadShortlist));
        assert!(flags.any());
        assert!(!flags.is_off());
    }

    #[test]
    fn the_harness_default_enables_saving_paths_not_redundant_hints() {
        let flags = JevFlags::harness_default();
        assert!(flags.enabled, "master switch is on by policy");
        assert!(!flags.shadow, "active, not shadow, by policy");
        for lever in [
            JevLever::P1ToolFamily,
            JevLever::P3CompactionRecorte,
            JevLever::P6SkillSuggestion,
            JevLever::A1FileToEdit,
            JevLever::A4WebResults,
            JevLever::A5MemoryRank,
            JevLever::A6TestToRun,
            JevLever::B1IntentRouting,
            JevLever::B3SubagentType,
            JevLever::C4DiffRisk,
            JevLever::C5ErrorPriority,
            JevLever::D3PostCompaction,
            JevLever::D5MemoryCaptureGate,
            // Deterministic: stores the original first, and breaks the cache
            // only in batches that pay for it or at moments it is cold.
            JevLever::D6HistoryEviction,
            JevLever::B7SubagentModel,
            // The token-saving lanes, including the three that spend a utility
            // call: the crushers and the importance pass are free, and the
            // utility lanes are bounded (24 KiB floor), guarded per task, and
            // vetoable by the lane decision.
            JevLever::ECrushers,
            JevLever::EImportance,
            JevLever::EReadReuse,
            JevLever::ECheapCompress,
        ] {
            assert!(flags.lever_active(lever), "{} must be on", lever.as_str());
        }
        assert!(
            !flags.e_retention,
            "the retention lane asks one question per chunk; its cost is unmeasured, so it waits"
        );
        assert!(
            !flags.d2_big_output_retention,
            "D2 asked at ingest and never dropped (74 keep, 0 drop): a Jev call per big output for nothing"
        );
        assert!(
            !flags.d6_warm_batches,
            "D6 rewrites sent history on a warm cache only once its payback is measured"
        );
        assert!(
            !flags.b2_local_model,
            "no code routes a main round to the utility, so the lever must not claim a saving"
        );
        assert!(
            !flags.e_cheap_agent,
            "utility explore children are opt-in until their reports are measured"
        );
        assert!(
            !flags.lever_active(JevLever::P2ReadShortlist),
            "P2 paid a Jev call per document read and narrowed none, so it is opt-in"
        );
        for lever in [
            JevLever::B6DelegationHint,
            JevLever::C1PrematureStop,
            JevLever::C3CompletionCheck,
            // On by the owner's decision without a benchmark; each has a
            // `[jev.ladder]` key that turns it off.
            JevLever::B8StableTools,
            JevLever::B8ReviewHygiene,
            JevLever::F1FollowupLabel,
        ] {
            assert!(flags.lever_active(lever), "{} must be on", lever.as_str());
        }
        assert!(!flags.is_off());
    }

    /// B6 asks only when a worker is available; its consumer handles that gate.
    #[test]
    fn b6_delegation_hint_is_enabled_by_default() {
        let flags = JevFlags::harness_default();
        assert!(flags.lever_active(JevLever::B6DelegationHint));
        assert!(flags.lever_asks(JevLever::B6DelegationHint));
        assert!(flags.lever_asks(JevLever::C1PrematureStop));
        assert!(flags.lever_asks(JevLever::C3CompletionCheck));
        assert!(
            !flags
                .with_enabled(false)
                .lever_asks(JevLever::B6DelegationHint)
        );
    }

    #[test]
    fn unset_switches_keep_the_default_and_explicit_ones_win() {
        let flags =
            JevFlags::harness_default().overlaid(None, None, None, JevLadderOverlay::default());
        assert!(flags.enabled && flags.p1_tool_family);

        let off = JevFlags::harness_default().overlaid(
            Some(false),
            None,
            None,
            JevLadderOverlay::default(),
        );
        assert!(!off.enabled);
        assert!(
            !off.p1_tool_family && !off.p6_skill_suggestion,
            "the master switch gates every lever"
        );
    }

    #[test]
    fn the_environment_tier_can_disable_and_enable() {
        let via_env_off = JevFlags::harness_default().overlaid(
            None,
            Some(false),
            None,
            JevLadderOverlay::default(),
        );
        assert!(!via_env_off.enabled);
        let via_env_on =
            JevFlags::default().overlaid(None, Some(true), None, JevLadderOverlay::default());
        assert!(via_env_on.enabled);
        // Config beats environment when both speak.
        let both = JevFlags::harness_default().overlaid(
            Some(false),
            Some(true),
            None,
            JevLadderOverlay::default(),
        );
        assert!(!both.enabled, "an explicit config value is authoritative");
    }

    #[test]
    fn a_single_lever_can_be_turned_off_without_touching_the_rest() {
        let flags = JevFlags::harness_default().overlaid(
            None,
            None,
            Some(true),
            JevLadderOverlay {
                p6_skill_suggestion: Some(false),
                ..JevLadderOverlay::default()
            },
        );
        assert!(flags.enabled);
        assert!(flags.shadow, "shadow can be turned on explicitly");
        assert!(!flags.p6_skill_suggestion);
        assert!(flags.p1_tool_family, "other levers keep the default");
        assert!(!flags.lever_active(JevLever::P6SkillSuggestion));
    }

    /// The P2 key stays so a user can opt back in.
    #[test]
    fn an_opt_in_lever_can_be_turned_on() {
        let flags = JevFlags::harness_default().overlaid(
            None,
            None,
            None,
            JevLadderOverlay {
                p2_read_shortlist: Some(true),
                ..JevLadderOverlay::default()
            },
        );
        assert!(flags.lever_active(JevLever::P2ReadShortlist));
    }

    /// Auto's two rules are on by default and each has its own off key (an
    /// A/B arm turns one off alone); they mean nothing without Auto itself, so
    /// turning Auto off turns them off.
    #[test]
    fn autos_rules_are_on_by_default_and_follow_their_keys_and_the_auto_lever() {
        let overlaid = |ladder| JevFlags::harness_default().overlaid(None, None, None, ladder);
        let default = overlaid(JevLadderOverlay::default());
        assert!(default.lever_active(JevLever::B8StableTools));
        assert!(default.lever_active(JevLever::B8ReviewHygiene));
        let tools_off = overlaid(JevLadderOverlay {
            b8_stable_tools: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!tools_off.lever_active(JevLever::B8StableTools));
        assert!(tools_off.lever_active(JevLever::B8ReviewHygiene));
        let review_off = overlaid(JevLadderOverlay {
            b8_review_hygiene: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!review_off.lever_active(JevLever::B8ReviewHygiene));
        assert!(review_off.lever_active(JevLever::B8StableTools));
        let auto_off = overlaid(JevLadderOverlay {
            b8_execution_mode: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!auto_off.lever_active(JevLever::B8StableTools));
        assert!(!auto_off.lever_active(JevLever::B8ReviewHygiene));
    }

    /// The follow-up label is on by default, its key turns it off, and the
    /// master switch still wins.
    #[test]
    fn the_followup_label_is_on_by_default_and_follows_its_key_and_the_master_switch() {
        let overlaid =
            |enabled, ladder| JevFlags::harness_default().overlaid(enabled, None, None, ladder);
        assert!(
            overlaid(None, JevLadderOverlay::default()).lever_active(JevLever::F1FollowupLabel)
        );
        let off = JevLadderOverlay {
            f1_followup_label: Some(false),
            ..JevLadderOverlay::default()
        };
        assert!(!overlaid(None, off).lever_active(JevLever::F1FollowupLabel));
        assert!(
            !overlaid(Some(false), JevLadderOverlay::default())
                .lever_active(JevLever::F1FollowupLabel)
        );
        assert_eq!(JevLever::F1FollowupLabel.as_str(), "f1_followup_label");
    }

    /// The step battery, the work-shape hint and utility children ship on,
    /// each turns off alone, and the two that refine B6 and B7 follow them.
    #[test]
    fn the_battery_switches_default_on_and_follow_their_parent_levers() {
        let overlaid = |ladder| JevFlags::harness_default().overlaid(None, None, None, ladder);
        let default = overlaid(JevLadderOverlay::default());
        for lever in [
            JevLever::B2StepBattery,
            JevLever::B6WorkShape,
            JevLever::B7UtilityChildren,
        ] {
            assert!(default.lever_active(lever), "{}", lever.as_str());
        }
        let battery_off = overlaid(JevLadderOverlay {
            b2_step_battery: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!battery_off.lever_active(JevLever::B2StepBattery));
        assert!(
            battery_off.lever_active(JevLever::B2MicroEffort),
            "the old effort question stays"
        );
        let hint_off = overlaid(JevLadderOverlay {
            b6_delegation_hint: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!hint_off.lever_active(JevLever::B6WorkShape));
        let b7_off = overlaid(JevLadderOverlay {
            b7_subagent_model: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!b7_off.lever_active(JevLever::B7UtilityChildren));
        assert!(default.lever_active(JevLever::EPlanningChurn));
        let churn_off = overlaid(JevLadderOverlay {
            e_planning_churn: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!churn_off.lever_active(JevLever::EPlanningChurn));
        assert_eq!(JevLever::EPlanningChurn.as_str(), "e_planning_churn");
        let master_off = JevFlags::harness_default().overlaid(
            Some(false),
            None,
            None,
            JevLadderOverlay::default(),
        );
        assert!(!master_off.lever_active(JevLever::B2StepBattery));
        assert_eq!(JevLever::B7UtilityChildren.as_str(), "b7_utility_children");
    }

    /// Auto v2's two levers ship on, each has its own off switch, and both
    /// mean nothing without Auto itself.
    #[test]
    fn auto_v2_levers_default_on_and_each_turns_off_alone() {
        let overlaid = |ladder| JevFlags::harness_default().overlaid(None, None, None, ladder);
        let default = overlaid(JevLadderOverlay::default());
        assert!(default.lever_active(JevLever::B8CriteriaV2));
        assert!(default.lever_active(JevLever::B8UpOnly));
        let criteria_off = overlaid(JevLadderOverlay {
            b8_criteria_v2: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!criteria_off.lever_active(JevLever::B8CriteriaV2));
        assert!(criteria_off.lever_active(JevLever::B8UpOnly));
        let up_off = overlaid(JevLadderOverlay {
            b8_up_only: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(up_off.lever_active(JevLever::B8CriteriaV2));
        assert!(!up_off.lever_active(JevLever::B8UpOnly));
        let auto_off = overlaid(JevLadderOverlay {
            b8_execution_mode: Some(false),
            ..JevLadderOverlay::default()
        });
        assert!(!auto_off.lever_active(JevLever::B8CriteriaV2));
        assert!(!auto_off.lever_active(JevLever::B8UpOnly));
        assert!(!JevFlags::off().lever_active(JevLever::B8UpOnly));
        assert_eq!(JevLever::B8CriteriaV2.as_str(), "b8_criteria_v2");
        assert_eq!(JevLever::B8UpOnly.as_str(), "b8_up_only");
    }

    #[test]
    fn the_status_label_says_what_the_tui_badge_shows() {
        let enabled = JevFlags::harness_default();
        assert_eq!(enabled.status(true).label(), "jev");
        assert!(enabled.status(true).active());
        // No credential ⇒ the seam cannot act, and the badge says why.
        assert_eq!(enabled.status(false).label(), "jev:no-key");
        assert!(!enabled.status(false).active());
        // Shadow ⇒ observation only, and the badge distinguishes it.
        let shadow = enabled.with_shadow(true);
        assert_eq!(shadow.status(true).label(), "jev·shadow");
        assert!(shadow.status(true).active());
        // Disabled ⇒ off no matter the credential.
        let off = JevFlags::default();
        assert_eq!(off.status(true).label(), "jev:off");
        assert!(!off.status(true).active());
    }

    #[test]
    fn b2_model_tier_defaults_on_while_c6_remains_off() {
        let flags = JevFlags::harness_default();
        // B2 is still limited to the caller's automatic-effort mode gate.
        assert!(flags.b2_model_tier);
        assert!(
            !flags.c6_injection_screen,
            "C6 (per-output cost) waits for its gate"
        );
        let on = flags.overlaid(
            None,
            None,
            None,
            JevLadderOverlay {
                b2_model_tier: Some(true),
                c6_injection_screen: Some(true),
                ..JevLadderOverlay::default()
            },
        );
        assert!(
            on.b2_model_tier && on.c6_injection_screen,
            "both are switchable"
        );
    }
}
