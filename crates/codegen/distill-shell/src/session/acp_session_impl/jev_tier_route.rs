// Modified for Distill by Samuel Fajreldines, 2026.
//! B2 (tier): in UltraSave and UltraFast one Jev decision per main round picks
//! which of the user's three chosen models runs it: main (the session model),
//! worker, or utility. Nothing outside those three is ever a candidate.

use distill_workspace::jev::catalog::routing;
use distill_workspace::jev::flags::JevLever;

use super::*;

pub(super) const TIER_QUESTION: &str = "execution_tier";

/// Client notice: tier routing is not running in this session, with the reason.
pub(super) const TIER_ROUTING_UNAVAILABLE_METHOD: &str = "x.ai/session/tier_routing/unavailable";

/// A routed round failed earlier in this turn; the next turn may route again,
/// so this reason is not worth a session notice.
const TIER_ROUTE_OFF_FOR_TURN: &str = "tier route off for this turn";

/// The user's three models, named by role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Tier {
    Utility,
    Worker,
    Main,
}

impl Tier {
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Utility => "utility",
            Self::Worker => "worker",
            Self::Main => "main",
        }
    }
}

/// A tier and the model id it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TierEntry {
    pub(super) tier: Tier,
    pub(super) model: String,
}

/// One entry per distinct model, cheapest first (utility, worker, main).
/// `entries` is in priority order (main, worker, utility): when two roles name
/// the same model the higher-priority role keeps it, so the main model is
/// never replaced by an alias of itself.
pub(super) fn dedupe_tiers(entries: Vec<TierEntry>) -> Vec<TierEntry> {
    let mut kept: Vec<TierEntry> = Vec::new();
    for entry in entries {
        if !kept.iter().any(|other| other.model == entry.model) {
            kept.push(entry);
        }
    }
    kept.sort_by_key(|entry| entry.tier);
    kept
}

/// The tier Jev picked. Probability mass is read cheapest first, so an even
/// split lands on the cheaper model; labels outside the candidates are ignored.
pub(super) fn compose_tier(
    answers: &distill_workspace::jev::JevAnswerSet,
    entries: &[TierEntry],
) -> Option<Tier> {
    let offered: Vec<routing::EffortChoice> = entries
        .iter()
        .map(|entry| routing::EffortChoice {
            id: entry.tier.id().to_owned(),
            description: String::new(),
        })
        .collect();
    let picked = routing::compose_micro_effort_for(
        answers,
        &offered,
        TIER_QUESTION,
        distill_tool_types::JEV_CHOICE_QUANTILE,
    )?;
    entries
        .iter()
        .find(|entry| entry.tier.id() == picked)
        .map(|entry| entry.tier)
}

fn tier_policy(mode: distill_tool_types::ExecutionMode) -> &'static str {
    if mode == distill_tool_types::ExecutionMode::Ultrasave {
        "UltraSave: choose the cheapest of the user's chosen models that still completes this step correctly. Count total money including retries and rework. Preserve correctness and required verification."
    } else {
        "UltraFast: choose the fastest of the user's chosen models (lowest latency, highest throughput) that still completes this step correctly. Preserve correctness and required verification."
    }
}

fn tier_instructions(mode: distill_tool_types::ExecutionMode) -> &'static str {
    if mode == distill_tool_types::ExecutionMode::Ultrasave {
        "Pick the cheapest of the user's chosen models that will still complete this step correctly. Default to the cheapest candidate for reading, searching, editing from a clear plan, running checks and fixing a known failure; choose a more capable one only when this step needs it (an unexplained failure after a retry, a design decision, a subtle correctness judgment). Preserve correctness and required verification. Count retries and rework. When `prefix_cached` is true, switching re-reads the prompt uncached; switch only when the saving clearly outweighs that."
    } else {
        "Pick the fastest of the user's chosen models (lower latency, higher throughput; smaller models are usually faster) that will still complete this step correctly. Default to the fastest candidate for reading, searching, editing from a clear plan, running checks and fixing a known failure; choose a more capable one only when this step needs it (an unexplained failure after a retry, a design decision, a subtle correctness judgment). Preserve correctness and required verification. Count retries and rework as time. When `prefix_cached` is true, switching re-reads the prompt uncached, which costs time; switch only when the time saved clearly outweighs that."
    }
}

fn tier_questions(
    mode: distill_tool_types::ExecutionMode,
    entries: &[(Tier, String)],
) -> Option<std::collections::BTreeMap<String, distill_workspace::jev::Question>> {
    let criteria = entries
        .iter()
        .map(|(tier, description)| {
            (
                tier.id().to_owned(),
                serde_json::Value::String(description.clone()),
            )
        })
        .collect();
    let question = distill_workspace::jev::Question::choice(
        format!(
            "Which of the user's chosen models should run the single model call described in `micro_action`? {} \
             Judge this step only. Benchmarks and list prices are evidence, not guarantees.",
            tier_instructions(mode)
        ),
        criteria,
    )
    .ok()?;
    Some([(TIER_QUESTION.to_owned(), question)].into())
}

impl SessionActor {
    /// Whether the effective mode's policy row routes rounds among the user's models.
    fn mode_routes_tiers(&self) -> bool {
        self.mode_policy().runtime.tier_routing != distill_tool_types::TierRouting::Off
    }

    /// Whether this round may choose among the user's three models.
    pub(super) fn tier_routing_allowed(&self) -> bool {
        self.mode_routes_tiers()
            && self
                .jev_effort_auto
                .load(std::sync::atomic::Ordering::Relaxed)
            && !self.child_model_routing_locked()
            && !self.child_jev_routing_locked()
            && !self.jev_ledger.borrow().tier_route_off
            && crate::jev::lever_active(JevLever::B2ExecutionTier)
    }

    /// Why `tier_routing_allowed` said no, for the skip record.
    fn tier_block_reason(&self) -> &'static str {
        if !self.mode_routes_tiers() {
            "the mode's policy row does not route tiers"
        } else if !self
            .jev_effort_auto
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            "effort is not auto"
        } else if self.child_model_routing_locked() || self.child_jev_routing_locked() {
            "model routing is locked"
        } else if self.jev_ledger.borrow().tier_route_off {
            TIER_ROUTE_OFF_FOR_TURN
        } else {
            "lever b2_execution_tier is off"
        }
    }

    /// Tells the client, once per session, why tier routing is not running, so
    /// an UltraSave/UltraFast round on the main model only is not silent. A
    /// child stays quiet: the root's notice covers the tree.
    fn notify_tier_routing_blocked(&self, reason: &str) {
        if reason == TIER_ROUTE_OFF_FOR_TURN
            || self.startup_hints.is_subagent
            || std::mem::replace(&mut self.jev_ledger.borrow_mut().tier_block_notified, true)
        {
            return;
        }
        let payload = serde_json::json!({
            "sessionId": self.session_info.id.0.as_ref(),
            "mode": self.execution_mode.load(),
            "auto": self.execution_mode.is_auto(),
            "reason": reason,
        });
        if let Ok(params) = serde_json::value::to_raw_value(&payload) {
            self.notifications
                .gateway
                .forward_fire_and_forget(acp::ExtNotification::new(
                    TIER_ROUTING_UNAVAILABLE_METHOD,
                    params.into(),
                ));
        }
    }

    /// The worker the user chose: the session override, else `[models] worker`.
    pub(super) fn tier_worker_slug(&self) -> Option<String> {
        let session = self
            .rebuild_spec
            .worker_override
            .read()
            .as_ref()
            .map(|worker| worker.model_id.clone());
        session.unwrap_or_else(crate::jev::worker_model)
    }

    /// Picks this round's model among main, worker and utility. `true` when a
    /// non-main model now runs the round (`cfg` is replaced); `false` keeps
    /// `cfg` on the main model. A failed request later puts the rest of the
    /// turn back on the session model (see `undo_local_route`).
    pub(super) async fn jev_route_execution_tier(&self, cfg: &mut SamplingConfig) -> bool {
        self.jev_ledger.borrow_mut().tier_route_slug = None;
        let skip = |reason: &str| {
            crate::jev::record_item(JevLever::B2ExecutionTier, "skip", reason, None, None);
            distill_telemetry::unified_log::info(
                "jev tier route skipped",
                Some(self.session_info.id.0.as_ref()),
                Some(serde_json::json!({ "reason": reason })),
            );
            false
        };
        if !self.tier_routing_allowed() {
            // A mode whose row never routes says nothing; a routing mode explains a skip.
            let ultra = self.mode_routes_tiers();
            if ultra {
                self.notify_tier_routing_blocked(self.tier_block_reason());
            }
            return ultra && skip(self.tier_block_reason());
        }
        if self.escalation_tier_floor() == Some(Tier::Main) {
            crate::jev::record_item(
                JevLever::Escalation,
                "tier:floor_main",
                "the tier floor leaves only the main model",
                None,
                None,
            );
            return false;
        }
        // Account Auto has model authority; Jev must not choose the model there.
        // A pinned route (an explicit `--model`) leaves the model to the user; only
        // an unpinned Auto route, or Auto enabled globally, owns it.
        let route = crate::agent::account_routing::AccountRoute::read(&cfg.extra_headers)
            .ok()
            .flatten();
        if let Some(route) = route.as_ref().filter(|route| !route.pinned) {
            let reason = format!("account Auto route {:?} owns the model", route.option_id);
            self.notify_tier_routing_blocked(&reason);
            return skip(&reason);
        }
        if crate::accounts::AccountStore::default()
            .load_routing()
            .is_ok_and(|routing| routing.enabled)
        {
            let reason = "account Auto routing is enabled";
            self.notify_tier_routing_blocked(reason);
            return skip(reason);
        }
        let mode = self.execution_mode.load();
        let creds = self.chat_state_handle.get_credentials().await;
        let conversation = self.chat_state_handle.get_conversation().await;
        let estimate = self.jev_prompt_token_estimate(&conversation).await;
        let resolve = |slug: &str| self.aux_sampler_config_with(slug, &creds);
        let utility_slug =
            crate::jev_cheap::utility_catalog_model(&self.models_manager, &[], &resolve);
        let mut resolved: Vec<(TierEntry, Option<SamplingConfig>)> = vec![(
            TierEntry {
                tier: Tier::Main,
                model: cfg.model.clone(),
            },
            None,
        )];
        let mut slugs: Vec<(Tier, String)> = Vec::new();
        for (tier, slug) in [
            (Tier::Worker, self.tier_worker_slug()),
            (Tier::Utility, utility_slug),
        ] {
            let Some(slug) = slug else {
                skip(&format!("no {} model configured", tier.id()));
                continue;
            };
            match self.resolve_routed_model(&slug, cfg, &creds, &conversation, estimate) {
                Ok(routed) => {
                    slugs.push((tier, slug.clone()));
                    resolved.push((
                        TierEntry {
                            tier,
                            model: routed.config.model.clone(),
                        },
                        Some(routed.config),
                    ));
                }
                Err(error) => {
                    skip(&format!(
                        "{} candidate `{slug}` dropped: {error}",
                        tier.id()
                    ));
                }
            }
        }
        let all_entries = dedupe_tiers(resolved.iter().map(|(entry, _)| entry.clone()).collect());
        let entries =
            super::escalation::at_or_above_floor(all_entries.clone(), self.escalation_tier_floor());
        if entries.len() < 2 {
            return skip("fewer than two distinct usable candidates");
        }
        let config_of = |tier: Tier| -> Option<&SamplingConfig> {
            resolved
                .iter()
                .find(|(entry, _)| entry.tier == tier)
                .and_then(|(_, config)| config.as_ref())
        };
        // The battery needs no candidate facts: the table maps the step to a tier.
        if crate::jev::lever_active(JevLever::B2StepBattery) {
            let Some((tier, answers, step)) =
                Box::pin(self.battery_tier(&entries, &all_entries)).await
            else {
                return skip("no step battery answer; the main model keeps the round");
            };
            let confidence =
                answers.confidence(distill_workspace::jev::catalog::battery::STEP_KIND_QUESTION);
            return self.apply_routed_tier(
                cfg,
                tier,
                &slugs,
                &config_of,
                (confidence, &answers),
                Some(&step),
            );
        }
        let candidates: Vec<(Tier, &SamplingConfig)> = entries
            .iter()
            .filter_map(|entry| {
                if entry.tier == Tier::Main {
                    Some((entry.tier, &*cfg))
                } else {
                    config_of(entry.tier).map(|config| (entry.tier, config))
                }
            })
            .collect();
        let facts = crate::jev_model_facts::model_facts(
            &candidates
                .iter()
                .map(|(_, config)| (config.model.as_str(), config.base_url.as_str()))
                .collect::<Vec<_>>(),
        );
        let list_prices = crate::jev_model_facts::catalog_list_pricing(
            &candidates
                .iter()
                .map(|(_, config)| (config.model.as_str(), config.base_url.as_str()))
                .collect::<Vec<_>>(),
        );
        let descriptions: Vec<(Tier, String)> = candidates
            .iter()
            .map(|(tier, config)| {
                let role = match tier {
                    Tier::Main => "the session's main model",
                    Tier::Worker => "the user's worker model",
                    Tier::Utility => "the user's utility model",
                };
                (
                    *tier,
                    format!(
                        "{} ({role}), {} token window",
                        self.model_display_name(&config.model),
                        config.context_window
                    ),
                )
            })
            .collect();
        let Some(questions) = tier_questions(mode, &descriptions) else {
            return skip("tier question could not be built");
        };
        let main_name = self.model_display_name(&cfg.model);
        let mut state = self.micro_effort_state(cfg, &main_name, estimate).await;
        state["step"] = state["micro_action"]["step"].clone();
        state["execution_policy"] = serde_json::json!(tier_policy(mode));
        state["failed_tool_calls_this_turn"] =
            serde_json::json!(self.jev_ledger.borrow().facts.failed_tool_count());
        state["previous_dispatch"] = serde_json::json!(self.jev_ledger.borrow().last_execution);
        state["candidates"] = serde_json::Value::Array(
            candidates
                .iter()
                .zip(facts.into_iter().zip(list_prices))
                .map(|((tier, config), (facts, list_price))| {
                    serde_json::json!({
                        "id": tier.id(),
                        "model_id": config.model,
                        "facts": facts,
                        "list_price_per_token": list_price,
                    })
                })
                .collect(),
        );
        let prefix_cached = self.jev_ledger.borrow().last_main_prompt_tokens().is_some();
        state["prefix_cached"] = serde_json::json!(prefix_cached);
        state["list_price_note"] = serde_json::json!(
            "list_price_per_token is the OpenRouter list price of the same model id; the user's endpoint may bill differently; use only to rank relative cost."
        );
        state["switch_cost"] = serde_json::json!(if prefix_cached {
            "A model different from the previous dispatch re-reads the whole prompt uncached."
        } else {
            "No reusable main prefix is recorded for the current tools/history, so a model switch has no cached-prefix advantage to give up."
        });
        let Some(answers) = crate::jev::ask_item(JevLever::B2ExecutionTier, state, questions).await
        else {
            return skip("Jev gave no answer");
        };
        let confidence = answers.confidence(TIER_QUESTION);
        let Some(mut tier) = compose_tier(&answers, &entries) else {
            crate::jev::record_item(
                JevLever::B2ExecutionTier,
                "defer",
                "no usable tier answer; the main model keeps the round",
                confidence,
                Some(&answers),
            );
            return false;
        };
        if let Some(kept) = self.escalation_refused_switch(tier, &all_entries) {
            tier = kept;
        }
        self.apply_routed_tier(cfg, tier, &slugs, &config_of, (confidence, &answers), None)
    }

    /// The tier the step battery picks for this round among `entries`, with
    /// the answer it came from. The battery is asked with the same bytes as
    /// the effort pass, so whichever asks first pays and the other reads the
    /// decision memo. The battery knows nothing about the prompt cache, so a
    /// pick that moves a turn to a cheaper model on a prompt past the free
    /// switch size keeps the previous model, with or without a live
    /// escalation trigger: the switch would re-read the whole prompt uncached.
    async fn battery_tier(
        &self,
        entries: &[TierEntry],
        all_entries: &[TierEntry],
    ) -> Option<(
        Tier,
        distill_workspace::jev::JevAnswerSet,
        distill_workspace::jev::catalog::battery::StepPick,
    )> {
        use distill_workspace::jev::catalog::battery::{compose_step_tier, tier as rank};
        let (state, questions) = self.step_battery_request().await?;
        let answers = crate::jev::ask_item_as(
            JevLever::B2ExecutionTier,
            JevLever::B2StepBattery,
            state,
            questions,
        )
        .await?;
        let rank_of = |tier: Tier| match tier {
            Tier::Utility => rank::UTILITY,
            Tier::Worker => rank::WORKER,
            Tier::Main => rank::MAIN,
        };
        let offered: Vec<u8> = entries.iter().map(|entry| rank_of(entry.tier)).collect();
        let picked = compose_step_tier(&answers, &offered, distill_tool_types::JEV_CHOICE_QUANTILE)
            .and_then(|(picked, step)| {
                let tier = entries
                    .iter()
                    .map(|entry| entry.tier)
                    .find(|tier| rank_of(*tier) == picked)?;
                Some((tier, step))
            });
        let Some((mut tier, step)) = picked else {
            crate::jev::record_item(
                JevLever::B2ExecutionTier,
                "defer",
                "no usable step battery answer",
                None,
                Some(&answers),
            );
            return None;
        };
        // A live trigger records its own refusal row; the same rule holds without one.
        let kept = self
            .escalation_refused_switch(tier, all_entries)
            .or_else(|| {
                let kept = self.midturn_switch_keeps(tier, all_entries)?;
                crate::jev::record_item(
                    JevLever::B2ExecutionTier,
                    "tier:kept_cached_prefix",
                    &format!("kept {} over {}", kept.id(), tier.id()),
                    None,
                    None,
                );
                Some(kept)
            });
        if let Some(kept) = kept {
            tier = kept;
        }
        Some((tier, answers, step))
    }

    /// Runs the round on `tier`: `false` keeps the main model, `true` replaces
    /// `cfg` with the routed model's config.
    fn apply_routed_tier<'a>(
        &self,
        cfg: &mut SamplingConfig,
        tier: Tier,
        slugs: &[(Tier, String)],
        config_of: &dyn Fn(Tier) -> Option<&'a SamplingConfig>,
        (confidence, answers): (Option<f64>, &distill_workspace::jev::JevAnswerSet),
        step: Option<&distill_workspace::jev::catalog::battery::StepPick>,
    ) -> bool {
        // The battery's rows say which kind of step picked the tier.
        let step = step.map_or_else(String::new, |step| {
            format!(
                " (step {}{})",
                step.kind.id(),
                if step.costly { ", costly" } else { "" }
            )
        });
        if tier == Tier::Main {
            crate::jev::record_item(
                JevLever::B2ExecutionTier,
                "main",
                &format!("model {}{step}", cfg.model),
                confidence,
                Some(answers),
            );
            return false;
        }
        let Some(mut routed) = config_of(tier).cloned() else {
            crate::jev::record_item(
                JevLever::B2ExecutionTier,
                "skip",
                "chosen tier has no resolved config",
                None,
                None,
            );
            return false;
        };
        // Keep the effort only where the new model offers it; otherwise the
        // effort pass that follows chooses one from its own menu.
        routed.reasoning_effort = cfg.reasoning_effort.filter(|effort| {
            self.models_manager
                .model_supports_reasoning_effort_value(&routed.model, *effort)
        });
        crate::jev::record_item(
            JevLever::B2ExecutionTier,
            tier.id(),
            &format!("model {} for this round{step}", routed.model),
            confidence,
            Some(answers),
        );
        {
            let mut ledger = self.jev_ledger.borrow_mut();
            ledger.set_pending_route(routed.model.clone());
            ledger.tier_route_active = true;
            ledger.tier_route_touched = true;
            ledger.tier_route_slug = slugs
                .iter()
                .find(|(candidate, _)| *candidate == tier)
                .map(|(_, slug)| slug.clone());
        }
        *cfg = routed;
        true
    }

    /// Re-applies a non-main model an earlier round of the turn chose: the
    /// full endpoint and credentials of that model, not only its id. `false`
    /// when it no longer resolves or fits; the round then decides afresh.
    pub(super) async fn jev_resume_tier_route(
        &self,
        cfg: &mut SamplingConfig,
        slug: &str,
        effort: Option<distill_sampling_types::ReasoningEffort>,
    ) -> bool {
        if self.jev_ledger.borrow().tier_route_off || self.escalation_blocks_resume(slug) {
            return false;
        }
        let creds = self.chat_state_handle.get_credentials().await;
        let conversation = self.chat_state_handle.get_conversation().await;
        let estimate = self.jev_prompt_token_estimate(&conversation).await;
        let Ok(routed) = self.resolve_routed_model(slug, cfg, &creds, &conversation, estimate)
        else {
            return false;
        };
        let mut routed = routed.config;
        routed.reasoning_effort = effort;
        {
            let mut ledger = self.jev_ledger.borrow_mut();
            ledger.set_pending_route(routed.model.clone());
            ledger.tier_route_active = true;
            ledger.tier_route_touched = true;
            ledger.tier_route_slug = Some(slug.to_owned());
        }
        *cfg = routed;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tier: Tier, model: &str) -> TierEntry {
        TierEntry {
            tier,
            model: model.to_owned(),
        }
    }

    fn answer(choice: &str, probabilities: &[(&str, f64)]) -> distill_workspace::jev::JevAnswerSet {
        distill_workspace::jev::JevAnswerSet {
            model: "test-jev".to_owned(),
            answers: [(
                TIER_QUESTION.to_owned(),
                distill_workspace::jev::Answer::Choice {
                    choice: choice.to_owned(),
                    probabilities: probabilities
                        .iter()
                        .map(|(id, p)| ((*id).to_owned(), *p))
                        .collect(),
                    confidence: Some(0.9),
                },
            )]
            .into(),
            usage: Default::default(),
            request_id: None,
            latency_ms: 0,
        }
    }

    /// Paying for the same model twice under two names is waste, and the main
    /// model must stay main when a role aliases it.
    #[test]
    fn candidates_are_distinct_models_cheapest_first() {
        let kept = dedupe_tiers(vec![
            entry(Tier::Main, "sol"),
            entry(Tier::Worker, "sol"),
            entry(Tier::Utility, "luna"),
        ]);
        assert_eq!(
            kept,
            vec![entry(Tier::Utility, "luna"), entry(Tier::Main, "sol")]
        );
        let kept = dedupe_tiers(vec![
            entry(Tier::Main, "sol"),
            entry(Tier::Worker, "luna"),
            entry(Tier::Utility, "luna"),
        ]);
        assert_eq!(
            kept,
            vec![entry(Tier::Worker, "luna"), entry(Tier::Main, "sol")]
        );
    }

    /// An even split goes to the cheaper model: a wrong-by-a-little cheap pick is
    /// the accepted loss, a wrong expensive pick is the cost the mode exists to avoid.
    #[test]
    fn a_split_answer_goes_to_the_cheaper_model() {
        let entries = dedupe_tiers(vec![
            entry(Tier::Main, "sol"),
            entry(Tier::Worker, "terra"),
            entry(Tier::Utility, "luna"),
        ]);
        let split = answer("main", &[("utility", 0.1), ("worker", 0.4), ("main", 0.5)]);
        assert_eq!(compose_tier(&split, &entries), Some(Tier::Worker));
        let sure = answer(
            "main",
            &[("utility", 0.05), ("worker", 0.05), ("main", 0.9)],
        );
        assert_eq!(compose_tier(&sure, &entries), Some(Tier::Main));
        let cheap = answer("utility", &[("utility", 0.7), ("main", 0.3)]);
        assert_eq!(compose_tier(&cheap, &entries), Some(Tier::Utility));
    }

    /// A tier that was filtered out cannot win, and no usable answer leaves the
    /// main model on the round.
    #[test]
    fn unoffered_or_missing_answers_choose_nothing() {
        let entries = dedupe_tiers(vec![entry(Tier::Main, "sol"), entry(Tier::Utility, "luna")]);
        let worker_only = answer("worker", &[("worker", 1.0)]);
        assert_eq!(compose_tier(&worker_only, &entries), None);
        let empty = distill_workspace::jev::JevAnswerSet {
            model: "test-jev".to_owned(),
            answers: Default::default(),
            usage: Default::default(),
            request_id: None,
            latency_ms: 0,
        };
        assert_eq!(compose_tier(&empty, &entries), None);
    }

    #[test]
    fn the_question_offers_exactly_the_candidate_tiers() {
        let questions = tier_questions(
            distill_tool_types::ExecutionMode::Ultrasave,
            &[(Tier::Utility, "u".into()), (Tier::Main, "m".into())],
        )
        .expect("question");
        assert!(questions.contains_key(TIER_QUESTION));
        assert_eq!(questions.len(), 1);
    }

    /// Normal and UltraCode keep the session's model: only the two modes whose
    /// goal is money or speed may move a round, and a Jev answer queued for them
    /// is never consumed elsewhere.
    #[tokio::test(flavor = "current_thread")]
    async fn modes_without_a_cost_goal_never_route() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for mode in [
                    distill_tool_types::ExecutionMode::Normal,
                    distill_tool_types::ExecutionMode::Ultracode,
                ] {
                    let actor = super::super::support::plain_actor().await;
                    actor.execution_mode.store(mode);
                    actor
                        .jev_effort_auto
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    let mut cfg = SamplingConfig {
                        model: "main".into(),
                        ..Default::default()
                    };
                    crate::jev::set_test_decision_answers([Some(answer("utility", &[]))]);
                    assert!(!actor.jev_route_execution_tier(&mut cfg).await);
                    assert_eq!(cfg.model, "main");
                    assert_eq!(crate::jev::test_decision_answers_remaining(), 1);
                    crate::jev::clear_test_decision_answers();
                }
            })
            .await;
    }

    /// UltraSave without tier routing runs every round on the main model. The
    /// client hears why once per session, not on every round or turn, and a
    /// mode that never routes gets no notice.
    #[tokio::test(flavor = "current_thread")]
    async fn a_blocked_tier_route_is_announced_once_per_session() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let notices = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<
                    distill_acp_lib::AcpClientMessage,
                >| {
                    let mut found = Vec::new();
                    while let Ok(message) = rx.try_recv() {
                        if let distill_acp_lib::AcpClientMessage::ExtNotification(args) = message
                            && args.request.method.as_ref() == TIER_ROUTING_UNAVAILABLE_METHOD
                        {
                            found.push(
                                serde_json::from_str::<serde_json::Value>(
                                    args.request.params.get(),
                                )
                                .unwrap(),
                            );
                        }
                    }
                    found
                };
                let (gateway_tx, mut gateway_rx) = tokio::sync::mpsc::unbounded_channel();
                let (persistence_tx, _persistence_rx) = tokio::sync::mpsc::unbounded_channel();
                let actor = super::super::support::create_test_actor(
                    0,
                    256_000,
                    85,
                    gateway_tx,
                    persistence_tx,
                )
                .await;
                let mut cfg = SamplingConfig {
                    model: "main".into(),
                    ..Default::default()
                };

                actor
                    .execution_mode
                    .store(distill_tool_types::ExecutionMode::Normal);
                assert!(!actor.jev_route_execution_tier(&mut cfg).await);
                assert!(notices(&mut gateway_rx).is_empty(), "Normal never routes");

                actor
                    .execution_mode
                    .store(distill_tool_types::ExecutionMode::Ultrasave);
                actor
                    .jev_effort_auto
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                for _ in 0..3 {
                    assert!(!actor.jev_route_execution_tier(&mut cfg).await);
                }
                actor.jev_ledger.borrow_mut().take_rows();
                assert!(!actor.jev_route_execution_tier(&mut cfg).await);
                assert_eq!(cfg.model, "main");

                let found = notices(&mut gateway_rx);
                assert_eq!(found.len(), 1, "{found:?}");
                assert_eq!(found[0]["reason"], "effort is not auto");
                assert_eq!(found[0]["mode"], "ultrasave");
                assert_eq!(found[0]["sessionId"], "test-actor");
            })
            .await;
    }

    /// Tier routing follows the mode's policy row. UltraFast on its v2 row keeps
    /// the session's model, because a cheaper tier is not reliably a faster
    /// one; UltraSave routes on both rows, and UltraFast's `today` row still
    /// does.
    #[tokio::test(flavor = "current_thread")]
    async fn tier_routing_follows_the_modes_policy_row() {
        use super::super::mode_policy::set_v2_modes_for_tests;
        use distill_tool_types::{ExecutionMode, V2Modes};
        tokio::task::LocalSet::new()
            .run_until(async {
                let actor = super::super::support::plain_actor().await;
                actor
                    .jev_effort_auto
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                let all = V2Modes::default()
                    .with(ExecutionMode::Ultrafast)
                    .with(ExecutionMode::Ultrasave)
                    .with(ExecutionMode::Ultracode);
                for (rows, mode, routes) in [
                    (all, ExecutionMode::Ultrafast, false),
                    (all, ExecutionMode::Ultrasave, true),
                    (V2Modes::default(), ExecutionMode::Ultrafast, true),
                    (V2Modes::default(), ExecutionMode::Ultrasave, true),
                    (all, ExecutionMode::Normal, false),
                    (all, ExecutionMode::Ultracode, false),
                ] {
                    set_v2_modes_for_tests(Some(rows));
                    actor.execution_mode.store(mode);
                    assert_eq!(actor.mode_routes_tiers(), routes, "{mode:?} on {rows:?}");
                }
                set_v2_modes_for_tests(None);
            })
            .await;
    }

    /// With only one distinct model nothing is asked: a decision with a single
    /// option is a wasted request.
    #[tokio::test(flavor = "current_thread")]
    async fn fewer_than_two_candidates_ask_nothing() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let actor = super::super::support::plain_actor().await;
                actor
                    .execution_mode
                    .store(distill_tool_types::ExecutionMode::Ultrasave);
                actor
                    .jev_effort_auto
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                let mut cfg = SamplingConfig {
                    model: "main".into(),
                    ..Default::default()
                };
                crate::jev::set_test_decision_answers([Some(answer("utility", &[]))]);
                assert!(!actor.jev_route_execution_tier(&mut cfg).await);
                assert_eq!(crate::jev::test_decision_answers_remaining(), 1);
                crate::jev::clear_test_decision_answers();
            })
            .await;
    }
}
