// Modified for Distill by Samuel Fajreldines, 2026.
use agent_client_protocol as acp;
use distill_shell::sampling::types::{
    ReasoningEffort, ReasoningEffortOption, parse_reasoning_effort_meta,
    parse_reasoning_efforts_meta, supports_reasoning_effort_meta,
};
use indexmap::IndexMap;

use crate::slash::commands::effort_levels::legacy_effort_options;

/// Why an effort token could not be applied to a model.
/// Shared by `/effort`, the CLI deferred switch, and headless so they classify the same input identically and differ only in how they report the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffortTokenError {
    /// The target model does not advertise `supportsReasoningEffort`.
    Unsupported,
    /// The token is neither a menu id nor a canonical value offered by this model's menu.
    /// `offered` lists only the option ids this model's menu accepts, so `none`/`minimal` are not advertised when the model does not offer them.
    UnknownToken { token: String, offered: Vec<String> },
    /// No active model to resolve the effort against.
    NoActiveModel,
}

impl EffortTokenError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Unsupported => "current model does not support reasoning effort".to_string(),
            Self::UnknownToken { token, offered } => {
                if offered.is_empty() {
                    format!(
                        "unknown effort level '{token}'; this model has no selectable effort levels"
                    )
                } else {
                    format!(
                        "unknown effort level '{token}'; use one of: {}",
                        offered.join(", ")
                    )
                }
            }
            Self::NoActiveModel => "no active model to apply effort to".to_string(),
        }
    }
}

/// How a tier's effort reads in a toast, the status or the tier editor: the
/// level, or `auto`.
pub fn effort_setting_label(effort: Option<ReasoningEffort>) -> String {
    effort.map_or_else(|| "auto".to_owned(), |level| level.to_string())
}

/// A tier effort as the settings store it: `auto` (or empty) is `None`, any
/// other value must be a level.
pub fn parse_effort_setting(value: &str) -> Result<Option<ReasoningEffort>, String> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    value
        .parse()
        .map(Some)
        .map_err(|_| format!("unknown effort `{value}`"))
}

/// A worker model and its effort (`None` is auto).
type InstanceWorker = (Option<acp::ModelId>, Option<ReasoningEffort>);

/// This TUI process's worker. Several instances run at once and each keeps its
/// own worker, so `[models].worker` / `worker_effort` only seed it; afterwards
/// only this instance's worker commands change it. A static rather than a
/// thread-local because effects run on other threads.
#[cfg(not(test))]
static INSTANCE_WORKER: std::sync::OnceLock<parking_lot::Mutex<InstanceWorker>> =
    std::sync::OnceLock::new();

#[cfg(test)]
thread_local! {
    /// Each test thread seeds its own worker so parallel tests never share it.
    static TEST_INSTANCE_WORKER: std::cell::RefCell<Option<InstanceWorker>> =
        const { std::cell::RefCell::new(None) };
}

/// This instance's OpenRouter variant picks `[main, worker]`, seeded from the
/// config; the writes happen on other threads, so the modal reads this mirror.
static OPENROUTER_VARIANTS: parking_lot::Mutex<[Option<&'static str>; 2]> =
    parking_lot::Mutex::new([None, None]);

fn variant_label(variant: Option<String>) -> &'static str {
    match variant.as_deref() {
        None => "none",
        Some("nitro") => "nitro",
        Some("exacto") => "exacto",
        _ => "floor",
    }
}

/// The saved worker; its effort counts only when a model is set.
fn saved_worker() -> InstanceWorker {
    let model = distill_shell::jev::worker_model().map(acp::ModelId::new);
    let effort = model
        .as_ref()
        .and_then(|_| distill_shell::jev::worker_effort());
    (model, effort)
}

/// Run `f` on this instance's worker, seeding it from the config on first use.
fn with_instance_worker<R>(f: impl FnOnce(&mut InstanceWorker) -> R) -> R {
    #[cfg(test)]
    {
        TEST_INSTANCE_WORKER.with(|worker| f(worker.borrow_mut().get_or_insert_with(saved_worker)))
    }
    #[cfg(not(test))]
    {
        f(&mut INSTANCE_WORKER
            .get_or_init(|| parking_lot::Mutex::new(saved_worker()))
            .lock())
    }
}

/// Per-agent model state.
#[derive(Debug, Clone, Default)]
pub struct ModelState {
    pub available: IndexMap<acp::ModelId, acp::ModelInfo>,
    pub current: Option<acp::ModelId>,
    /// The optional worker model; independent of the active (main) session model.
    pub worker_model: Option<acp::ModelId>,
    /// The worker's effort; `None` is auto (Jev picks it per call).
    pub worker_effort: Option<ReasoningEffort>,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Set when the user asked for **auto effort** (`/effort auto`): the harness
    /// picks the effort for each model call, and the footer shows `(auto)`.
    /// A fixed level chosen afterwards clears it.
    pub effort_auto: bool,
    /// The session's exclusive mode, shown in the prompt footer and Models screen.
    pub execution_mode: distill_tool_types::ExecutionMode,
    /// The user's selection: Auto (Jev picks `execution_mode`) or a fixed mode.
    pub execution_mode_choice: distill_tool_types::ExecutionModeChoice,
    /// The `(main, worker)` models Auto routing chose for this session; `None`
    /// when the selected Main and Worker run as configured.
    pub auto_route: Option<(acp::ModelId, acp::ModelId)>,
    /// External override for the context window size (tokens).
    /// When set, `get_context_window()` returns this instead of reading from the current model's metadata.
    /// Used for subagent views where SubagentProgress reports the actual window size.
    context_window_override: Option<u64>,
}

impl ModelState {
    pub fn is_empty(&self) -> bool {
        self.available.is_empty()
    }

    /// Display name for the current model.
    /// The status-bar label: in auto effort the level is per model call, so the
    /// footer names the mode instead of the level it falls back to.
    ///
    /// Both footers (the welcome screen's and the session's) must agree, which is
    /// why the rule lives here rather than in either renderer.
    pub fn effort_label(&self, base: &str) -> String {
        if self.effort_auto {
            format!("{base} (auto)")
        } else {
            match self.reasoning_effort {
                Some(effort) => format!("{base} ({effort})"),
                None => base.to_string(),
            }
        }
    }

    pub fn current_model_name(&self) -> Option<String> {
        let current = self.current.as_ref()?;
        if let Some(model_info) = self.available.get(current) {
            Some(model_info.name.clone())
        } else {
            Some(current.0.to_string())
        }
    }

    /// Reads `_meta.autoRoute` from a session model state or a model-switch response.
    pub fn parse_auto_route(meta: Option<&acp::Meta>) -> Option<(acp::ModelId, acp::ModelId)> {
        let route = meta?.get("autoRoute")?;
        let id = |key: &str| route.get(key)?.as_str().map(acp::ModelId::new);
        Some((id("mainModelId")?, id("workerModelId")?))
    }

    pub fn display_name(&self, id: &acp::ModelId) -> String {
        self.available
            .get(id)
            .map_or_else(|| id.0.to_string(), |info| info.name.clone())
    }

    pub fn worker_model_name(&self) -> Option<String> {
        let id = self.worker_model.as_ref()?;
        Some(
            self.available
                .get(id)
                .map_or_else(|| id.0.to_string(), |info| info.name.clone()),
        )
    }

    /// The worker's name with its effort, as the footer shows it: `Luna (auto)`.
    pub fn worker_label(&self) -> Option<String> {
        let name = self.worker_model_name()?;
        Some(match self.worker_effort {
            Some(effort) => format!("{name} ({effort})"),
            None => format!("{name} (auto)"),
        })
    }

    /// This instance's worker model; `None` when the main model does all the
    /// work. Seeded once from `[models].worker`, so another instance's save
    /// never changes it.
    pub fn configured_worker_model() -> Option<acp::ModelId> {
        with_instance_worker(|worker| worker.0.clone())
    }

    /// This instance's worker effort; `None` is auto.
    pub fn configured_worker_effort() -> Option<ReasoningEffort> {
        with_instance_worker(|worker| worker.1)
    }

    /// The OpenRouter routing variant shown for the main (`worker == false`) or worker model.
    pub fn openrouter_variant(worker: bool) -> &'static str {
        OPENROUTER_VARIANTS.lock()[usize::from(worker)].get_or_insert_with(|| {
            variant_label(if worker {
                distill_shell::jev::worker_variant()
            } else {
                distill_shell::jev::main_variant()
            })
        })
    }

    pub fn set_openrouter_variant(worker: bool, value: &'static str) {
        OPENROUTER_VARIANTS.lock()[usize::from(worker)] = Some(value);
    }

    /// Replace this instance's worker; only its own worker commands (and their
    /// rollbacks) call this.
    pub fn set_instance_worker(model: Option<acp::ModelId>, effort: Option<ReasoningEffort>) {
        with_instance_worker(|worker| *worker = (model, effort));
    }

    /// Machine-readable model ID string for the current model (e.g. "grok-4.5").
    pub fn current_model_id_str(&self) -> Option<&str> {
        Some(self.current.as_ref()?.0.as_ref())
    }

    /// Total context window tokens for the current model (if available).
    fn current_context_window_tokens(&self) -> Option<u64> {
        let meta = self.available.get(self.current.as_ref()?)?.meta.as_ref()?;
        meta.get("totalContextTokens")
            .and_then(|value| match value {
                serde_json::Value::Number(number) => number.as_u64(),
                _ => None,
            })
    }

    /// Whether the current model accepts image input, read from the model's `meta` (the ACP extension point, same
    /// source as `totalContextTokens`). Honors an explicit `acceptsImages` bool, else an `inputModalities` array
    /// containing `"image"`. Once the ACP server populates the key, non-vision models get suppressed.
    pub fn current_model_accepts_images(&self) -> bool {
        let Some(meta) = self
            .current
            .as_ref()
            .and_then(|id| self.available.get(id))
            .and_then(|info| info.meta.as_ref())
        else {
            return true;
        };
        if let Some(accepts) = meta.get("acceptsImages").and_then(|v| v.as_bool()) {
            return accepts;
        }
        if let Some(modalities) = meta.get("inputModalities").and_then(|v| v.as_array()) {
            return modalities
                .iter()
                .any(|m| m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("image")));
        }
        true
    }

    /// The effective context window size (tokens): the override if set, else the current model's metadata.
    pub fn get_context_window(&self) -> Option<u64> {
        self.context_window_override
            .or_else(|| self.current_context_window_tokens())
    }

    /// Used for subagent views where SubagentProgress reports an actual window that may differ from the inherited model's metadata.
    pub fn override_context_window(&mut self, tokens: u64) {
        self.context_window_override = Some(tokens);
    }

    /// Drop an authoritative context-window value so callers can deliberately
    /// fall back to the current catalog metadata when the server did not send
    /// an effective window.
    pub fn clear_context_window_override(&mut self) {
        self.context_window_override = None;
    }

    /// Replace the available-model list.
    /// Leaves `current` and `reasoning_effort` alone; those change only via `/model`, create, or load.
    pub fn update_catalog(&mut self, new_available: IndexMap<acp::ModelId, acp::ModelInfo>) {
        self.available = new_available;
    }

    /// Set the current model and resolve reasoning effort from catalog meta.
    pub fn set_current(
        &mut self,
        model_id: acp::ModelId,
        effort_override: Option<ReasoningEffort>,
    ) {
        if self.current.as_ref() != Some(&model_id) {
            // A per-round child progress window belongs to the previous model.
            // Do not let it mask the newly selected model's catalog metadata.
            self.context_window_override = None;
        }
        self.current = Some(model_id.clone());
        self.reasoning_effort = effort_override.or_else(|| {
            self.available
                .get(&model_id)
                .and_then(|info| parse_reasoning_effort_meta(info.meta.as_ref()))
        });
    }

    /// The reasoning-effort menu for the current model. An unset or unsupported model yields no menu.
    /// A supported model uses the server list when present, else the built-in fallback.
    pub fn reasoning_effort_options(&self) -> Vec<ReasoningEffortOption> {
        match self.current.as_ref() {
            Some(id) => self.reasoning_effort_options_for(id),
            None => Vec::new(),
        }
    }

    /// Menu for a specific catalog model id (used by `/model`'s effort phase).
    /// `parse_reasoning_efforts_meta` returns `None` when the list is absent, not an array, or present but unusable.
    /// All of those fall back to the built-in menu, exactly as the shell's session picker does.
    pub(crate) fn reasoning_effort_options_for(
        &self,
        id: &acp::ModelId,
    ) -> Vec<ReasoningEffortOption> {
        let Some(info) = self.available.get(id) else {
            return Vec::new();
        };
        if !supports_reasoning_effort_meta(info.meta.as_ref()) {
            return Vec::new();
        }
        parse_reasoning_efforts_meta(info.meta.as_ref()).unwrap_or_else(legacy_effort_options)
    }

    /// Map a typed or selected effort token to its canonical value for the current model.
    /// Accepts a menu option id (case-insensitive) or a canonical level that appears as a value in that model's menu.
    /// Levels the model does not offer (e.g. `none` on grok-4.5) are rejected so the TUI fails instead of sending a blocked effort to the API.
    pub fn resolve_effort_token(&self, token: &str) -> Option<ReasoningEffort> {
        match self.current.as_ref() {
            Some(id) => self.resolve_effort_token_for(id, token),
            // No model yet: still parse so the deferred CLI switch can hold a token
            // It is re-validated with `resolve_effort_for_model` once a model is active
            None => token.parse::<ReasoningEffort>().ok(),
        }
    }

    /// [`Self::resolve_effort_token`] scoped to a specific catalog model id.
    pub(crate) fn resolve_effort_token_for(
        &self,
        id: &acp::ModelId,
        token: &str,
    ) -> Option<ReasoningEffort> {
        let options = self.reasoning_effort_options_for(id);
        if let Some(option) = options
            .iter()
            .find(|opt| opt.id.eq_ignore_ascii_case(token))
        {
            return Some(option.value);
        }
        let parsed = token.parse::<ReasoningEffort>().ok()?;
        options
            .iter()
            .find(|opt| opt.value == parsed)
            .map(|o| o.value)
    }

    /// Gate on the model's support flag first, then resolve the token (menu id or canonical level).
    /// This one decision is shared by `/effort`, the CLI deferred switch, and headless.
    /// Each caller only maps the [`EffortTokenError`] to its own error message.
    pub(crate) fn resolve_effort_for_model(
        &self,
        id: &acp::ModelId,
        token: &str,
    ) -> Result<ReasoningEffort, EffortTokenError> {
        let supports = self
            .available
            .get(id)
            .map(|info| supports_reasoning_effort_meta(info.meta.as_ref()))
            .unwrap_or(false);
        if !supports {
            return Err(EffortTokenError::Unsupported);
        }
        self.resolve_effort_token_for(id, token)
            .ok_or_else(|| EffortTokenError::UnknownToken {
                token: token.to_string(),
                // The offered list holds menu option ids only, matching `/effort` autocomplete
                // It never invents levels (none/minimal/…) the model does not offer
                offered: self
                    .reasoning_effort_options_for(id)
                    .into_iter()
                    .map(|opt| opt.id)
                    .collect(),
            })
    }

    /// Resolve a user-supplied name to a `ModelId` via case-insensitive ASCII match against the catalog.
    pub fn resolve_by_name_or_id(&self, query: &str) -> Option<acp::ModelId> {
        if let Some(id) = self.available.iter().find_map(|(id, info)| {
            if info.name.eq_ignore_ascii_case(query) || id.0.as_ref().eq_ignore_ascii_case(query) {
                Some(id.clone())
            } else {
                None
            }
        }) {
            return Some(id);
        }

        // Configured providers expose their catalog key through ACP, but the
        // routing id is often the value users know and paste into a tier field.
        // Resolve that id back to the visible entry so OpenRouter works in the
        // same picker as every other configured model.
        if query.contains('/')
            && let Some(key) = distill_shell::agent::config::configured_model_key(query)
        {
            let id = acp::ModelId::new(key);
            if self.available.contains_key(&id) {
                return Some(id);
            }
        }
        None
    }

    /// Whether the model is served by OpenRouter (`meta.openrouter`, set by the shell from the entry's base URL).
    pub fn is_openrouter(&self, id: &acp::ModelId) -> bool {
        self.available
            .get(id)
            .and_then(|info| info.meta.as_ref())
            .and_then(|meta| meta.get("openrouter"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    pub fn display_name_for(&self, id: &acp::ModelId) -> String {
        self.available
            .get(id)
            .map(|info| info.name.clone())
            .unwrap_or_else(|| id.0.to_string())
    }

    /// Cycle to the next model.
    pub fn next_model(&self) -> Option<acp::ModelId> {
        if self.available.is_empty() {
            None
        } else if let Some(ref current) = self.current {
            let idx = self.available.get_index_of(current)?;
            let idx = (idx + 1) % self.available.len();
            Some(self.available.get_index(idx)?.0.clone())
        } else {
            Some(self.available.first()?.0.clone())
        }
    }
}

impl From<Option<acp::SessionModelState>> for ModelState {
    fn from(state: Option<acp::SessionModelState>) -> Self {
        state
            .map(|state| {
                let auto_route = Self::parse_auto_route(state.meta.as_ref());
                let worker = state
                    .meta
                    .as_ref()
                    .filter(|_| auto_route.is_none())
                    .and_then(|meta| meta.get("workerModelId"));
                let (worker_model, worker_effort) = match worker {
                    Some(serde_json::Value::Null) => (None, None),
                    Some(serde_json::Value::String(id)) => (
                        (!id.is_empty()).then(|| acp::ModelId::new(id.clone())),
                        state
                            .meta
                            .as_ref()
                            .and_then(|meta| meta.get("workerEffort"))
                            .and_then(serde_json::Value::as_str)
                            .and_then(|value| parse_effort_setting(value).ok().flatten()),
                    ),
                    _ => (
                        Self::configured_worker_model(),
                        Self::configured_worker_effort(),
                    ),
                };
                let mut models = IndexMap::new();
                for model in state.available_models {
                    models.insert(model.model_id.clone(), model);
                }
                // The session's model can precede its catalog entry or outlive it.
                let current_model =
                    Some(state.current_model_id).filter(|id| !id.0.trim().is_empty());
                let reasoning_effort = current_model
                    .as_ref()
                    .and_then(|id| models.get(id))
                    .and_then(|info| parse_reasoning_effort_meta(info.meta.as_ref()));
                Self {
                    available: models,
                    current: current_model,
                    worker_model,
                    worker_effort,
                    reasoning_effort,
                    // A session starts in auto effort: the harness ships with
                    // `[jev] effort_auto` on (unset ⇒ on) and the shell seeds
                    // itself from the same value, so the footer must not claim a
                    // level the shell is not pinned to. Never restored from server
                    // metadata: the mode is live client-side state, and an
                    // explicit level (`/effort <level>`, `--effort`) clears it.
                    effort_auto: distill_shell::jev::effort_auto_cached(),
                    execution_mode: distill_tool_types::ExecutionMode::Normal,
                    execution_mode_choice: distill_tool_types::ExecutionModeChoice::Auto,
                    auto_route,
                    context_window_override: None,
                }
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn effort_label_ignores_execution_mode() {
        let mut state = ModelState::default();
        state.reasoning_effort = Some(ReasoningEffort::High);
        let off = state.effort_label("Model A");
        state.execution_mode = distill_tool_types::ExecutionMode::Ultracode;
        assert_eq!(state.effort_label("Model A"), off);
        state.effort_auto = true;
        assert_eq!(state.effort_label("Model A"), "Model A (auto)");
    }

    fn sample_models() -> ModelState {
        let mut state = ModelState::default();
        let id_a = acp::ModelId::new(Arc::from("model-a"));
        let id_b = acp::ModelId::new(Arc::from("model-b"));
        state.available.insert(
            id_a.clone(),
            acp::ModelInfo::new(id_a.clone(), "Model A".to_string()),
        );
        state.available.insert(
            id_b.clone(),
            acp::ModelInfo::new(id_b.clone(), "Model B".to_string()),
        );
        state.current = Some(id_a);
        state
    }

    #[test]
    fn test_current_model_name() {
        let state = sample_models();
        assert_eq!(state.current_model_name(), Some("Model A".to_string()));
    }

    #[test]
    fn test_next_model_cycles() {
        let state = sample_models();
        let next = state.next_model().unwrap();
        assert_eq!(next.0.as_ref(), "model-b");
    }

    #[test]
    fn test_next_model_wraps() {
        let mut state = sample_models();
        state.current = Some(acp::ModelId::new(Arc::from("model-b")));
        let next = state.next_model().unwrap();
        assert_eq!(next.0.as_ref(), "model-a");
    }

    #[test]
    fn test_empty_state() {
        let state = ModelState::default();
        assert!(state.is_empty());
        assert!(state.current_model_name().is_none());
        assert!(state.next_model().is_none());
    }

    /// The server's session model state for one model, as `session/new` reports it.
    fn sample_session_model_state() -> acp::SessionModelState {
        let id = acp::ModelId::new(Arc::from("m"));
        acp::SessionModelState::new(id.clone(), vec![acp::ModelInfo::new(id, "M".to_string())])
    }

    #[test]
    fn session_worker_metadata_overrides_instance_default() {
        ModelState::set_instance_worker(
            Some(acp::ModelId::new("default-worker")),
            Some(ReasoningEffort::Medium),
        );
        let mut wire = sample_session_model_state();
        let legacy = ModelState::from(Some(wire.clone()));
        assert_eq!(
            legacy.worker_model,
            Some(acp::ModelId::new("default-worker"))
        );
        assert_eq!(legacy.worker_effort, Some(ReasoningEffort::Medium));
        wire.meta = serde_json::json!({"workerModelId": "session-worker", "workerEffort": "high"})
            .as_object()
            .cloned();
        let state = ModelState::from(Some(wire.clone()));
        assert_eq!(
            state.worker_model,
            Some(acp::ModelId::new("session-worker"))
        );
        assert_eq!(state.worker_effort, Some(ReasoningEffort::High));
        wire.meta = serde_json::json!({"workerModelId": null, "workerEffort": "auto"})
            .as_object()
            .cloned();
        let state = ModelState::from(Some(wire));
        assert_eq!(state.worker_model, None);
        assert_eq!(state.worker_effort, None);
    }

    #[test]
    fn auto_route_wire_worker_does_not_replace_manual_worker() {
        ModelState::set_instance_worker(
            Some(acp::ModelId::new("default-worker")),
            Some(ReasoningEffort::Medium),
        );
        let mut wire = sample_session_model_state();
        wire.meta = serde_json::json!({
            "workerModelId": "routed-worker", "workerEffort": "high",
            "autoRoute": {"mainModelId": "routed-main", "workerModelId": "routed-worker"}
        })
        .as_object()
        .cloned();
        let state = ModelState::from(Some(wire));
        assert_eq!(
            state.worker_model,
            Some(acp::ModelId::new("default-worker"))
        );
        assert_eq!(state.worker_effort, Some(ReasoningEffort::Medium));
        assert_eq!(
            state.auto_route,
            Some((
                acp::ModelId::new("routed-main"),
                acp::ModelId::new("routed-worker")
            ))
        );
    }

    #[test]
    fn session_model_survives_missing_catalog_entry() {
        let id = acp::ModelId::new("chatgpt/session-model");
        for available in [Vec::new(), sample_session_model_state().available_models] {
            let state = ModelState::from(Some(acp::SessionModelState::new(id.clone(), available)));
            assert_eq!(state.current.as_ref(), Some(&id));
            assert_eq!(
                state.current_model_name().as_deref(),
                Some("chatgpt/session-model")
            );
            assert_eq!(state.current_model_id_str(), Some("chatgpt/session-model"));
            assert_eq!(state.reasoning_effort, None);
            assert_eq!(state.get_context_window(), None);
            let tiers = crate::views::prompt_widget::PromptModelTiers::from_model_state(&state)
                .expect("the session footer must retain the model before its catalog arrives");
            assert_eq!(tiers.main, state.effort_label("chatgpt/session-model"));
        }
    }

    #[test]
    fn session_model_gets_display_name_when_catalog_arrives() {
        let wire = sample_session_model_state();
        let mut state = ModelState::from(Some(acp::SessionModelState::new(
            wire.current_model_id.clone(),
            Vec::new(),
        )));
        assert_eq!(state.current_model_name().as_deref(), Some("m"));
        state.update_catalog(
            wire.available_models
                .into_iter()
                .map(|info| (info.model_id.clone(), info))
                .collect(),
        );
        assert_eq!(state.current.as_ref(), Some(&wire.current_model_id));
        assert_eq!(state.current_model_name().as_deref(), Some("M"));
    }

    #[test]
    fn blank_session_model_stays_unset() {
        for id in ["", " "] {
            let state = ModelState::from(Some(acp::SessionModelState::new(
                acp::ModelId::new(id),
                sample_session_model_state().available_models,
            )));
            assert!(state.current.is_none());
            assert!(state.current_model_name().is_none());
        }
    }

    /// The footer must name the pair Auto actually runs, not the configured
    /// Main/Worker: the screenshot bug showed GPT while Claude answered.
    #[test]
    fn auto_route_meta_drives_the_footer() {
        let main = acp::ModelId::new("claude/opus");
        let worker = acp::ModelId::new("claude/haiku");
        let meta = serde_json::json!({"autoRoute": {"mainModelId": "claude/opus", "workerModelId": "claude/haiku"}});
        let mut wire = acp::SessionModelState::new(
            main.clone(),
            vec![
                acp::ModelInfo::new(main.clone(), "Opus".to_string()),
                acp::ModelInfo::new(worker.clone(), "Haiku".to_string()),
            ],
        );
        wire.meta = meta.as_object().cloned();
        let mut state = ModelState::from(Some(wire));
        state.worker_model = Some(acp::ModelId::new("chatgpt/luna"));
        assert_eq!(state.auto_route, Some((main, worker)));
        let tiers =
            crate::views::prompt_widget::PromptModelTiers::from_model_state(&state).unwrap();
        assert!(tiers.main.starts_with("Auto → Opus"), "{}", tiers.main);
        assert_eq!(tiers.worker.as_deref(), Some("Auto → Haiku (auto)"));
        assert_eq!(
            ModelState::from(Some(sample_session_model_state())).auto_route,
            None
        );
    }

    fn state_with_meta(meta: Option<serde_json::Value>) -> ModelState {
        let id = acp::ModelId::new(Arc::from("m"));
        let mut state = ModelState::default();
        state.available.insert(
            id.clone(),
            acp::ModelInfo::new(id.clone(), "M".to_string())
                .meta(meta.and_then(|v| v.as_object().cloned())),
        );
        state.current = Some(id);
        state
    }

    /// A session starts in auto effort, mirroring the harness default the shell
    /// seeds itself with (`[jev] effort_auto`, unset ⇒ on). Phrased as a mirror
    /// rather than a literal so an owner who pins a level in the config is not
    /// contradicted by this test.
    #[test]
    fn a_session_starts_in_auto_effort() {
        let state = ModelState::from(Some(sample_session_model_state()));
        assert_eq!(
            state.effort_auto,
            distill_shell::jev::effort_auto_cached(),
            "the footer must name the mode the shell is in, not a level",
        );
    }

    /// Several TUI instances share `[models].worker`, so a session this instance
    /// creates or loads must show this instance's worker, not the saved one.
    #[test]
    fn a_session_takes_the_instance_worker() {
        let worker = acp::ModelId::new(Arc::from("instance-worker"));
        ModelState::set_instance_worker(Some(worker.clone()), Some(ReasoningEffort::Medium));
        let state = ModelState::from(Some(sample_session_model_state()));
        assert_eq!(state.worker_model, Some(worker));
        assert_eq!(state.worker_effort, Some(ReasoningEffort::Medium));
    }

    #[test]
    fn accepts_images_defaults_true_when_meta_absent() {
        // No current model, empty meta, and a meta without the key all default to `true`; a no-op until the server populates the key
        assert!(ModelState::default().current_model_accepts_images());
        assert!(state_with_meta(None).current_model_accepts_images());
        assert!(
            state_with_meta(Some(serde_json::json!({ "totalContextTokens": 256000 })))
                .current_model_accepts_images()
        );
    }

    #[test]
    fn reasoning_effort_options_renders_server_list() {
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "id": "balanced", "value": "medium", "label": "Balanced" },
                { "id": "deep", "value": "xhigh", "label": "Deep", "description": "Max" },
            ],
        })));
        let opts = state.reasoning_effort_options();
        let [first, second] = opts.as_slice() else {
            panic!("expected 2 options, got {}", opts.len());
        };
        assert_eq!(first.label, "Balanced");
        assert_eq!(first.value, ReasoningEffort::Medium);
        assert_eq!(second.id, "deep");
        assert_eq!(second.description.as_deref(), Some("Max"));
    }

    #[test]
    fn reasoning_effort_options_gate_first_empty_when_unsupported() {
        // A default state has no current model, so no menu
        assert!(ModelState::default().reasoning_effort_options().is_empty());
        // A model that does not support effort gets no menu, even with a list present
        let state = state_with_meta(Some(serde_json::json!({
            "reasoningEfforts": [{ "value": "high" }],
        })));
        assert!(state.reasoning_effort_options().is_empty());
    }

    #[test]
    fn reasoning_effort_options_falls_back_to_builtin_menu() {
        // Supported but no server list falls back to today's four-row built-in menu
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
        })));
        let ids: Vec<_> = state
            .reasoning_effort_options()
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(ids, ["xhigh", "high", "medium", "low"]);
    }

    #[test]
    fn reasoning_effort_options_falls_back_when_list_present_but_unusable() {
        // An explicit empty list, and a list whose every entry was skipped as invalid under version skew, both fall back to the built-in menu
        // Falling back rather than silently vanishing matches the shell picker
        for meta in [
            serde_json::json!({ "supportsReasoningEffort": true, "reasoningEfforts": [] }),
            serde_json::json!({
                "supportsReasoningEffort": true,
                "reasoningEfforts": [{ "value": "quantum" }],
            }),
        ] {
            let ids: Vec<_> = state_with_meta(Some(meta.clone()))
                .reasoning_effort_options()
                .into_iter()
                .map(|o| o.id)
                .collect();
            assert_eq!(ids, ["xhigh", "high", "medium", "low"], "for meta {meta}");
        }
    }

    #[test]
    fn resolve_effort_token_maps_remap_id_to_canonical_value() {
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "id": "deep", "value": "xhigh", "label": "Deep" },
                { "id": "high", "value": "high", "label": "High" },
            ],
        })));
        // The typed id resolves to its canonical wire value
        assert_eq!(
            state.resolve_effort_token("deep"),
            Some(ReasoningEffort::Xhigh)
        );
        assert_eq!(
            state.resolve_effort_token("DEEP"),
            Some(ReasoningEffort::Xhigh)
        );
        // Canonical level offered by the menu is accepted by value.
        assert_eq!(
            state.resolve_effort_token("high"),
            Some(ReasoningEffort::High)
        );
        // Levels the model does not offer (none/minimal on 4.5-style menus) are rejected; better than a server-side 400
        assert!(state.resolve_effort_token("minimal").is_none());
        assert!(state.resolve_effort_token("none").is_none());
        assert!(state.resolve_effort_token("bogus").is_none());
    }

    #[test]
    fn resolve_effort_token_accepts_none_only_when_menu_offers_it() {
        let with_none = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "value": "none", "label": "None", "default": true },
                { "value": "high", "label": "High" },
            ],
        })));
        assert_eq!(
            with_none.resolve_effort_token("none"),
            Some(ReasoningEffort::None)
        );

        let without_none = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
            "reasoningEfforts": [
                { "value": "high", "label": "High", "default": true },
                { "value": "low", "label": "Low" },
            ],
        })));
        assert!(without_none.resolve_effort_token("none").is_none());
        let err = without_none
            .resolve_effort_for_model(without_none.current.as_ref().unwrap(), "none")
            .unwrap_err();
        assert_eq!(
            err,
            EffortTokenError::UnknownToken {
                token: "none".to_string(),
                offered: vec!["high".to_string(), "low".to_string()],
            }
        );
        // The error copy must list only this model's options, never a hardcoded none/minimal/…
        // The rejected token may still appear quoted in "unknown effort level '…'"
        let msg = err.message();
        assert!(msg.contains("use one of: high, low"), "msg={msg}");
        let offered_half = msg
            .split_once("; ")
            .map(|(_, rest)| rest)
            .expect("message should have '; ' separator");
        assert!(
            !offered_half.contains("none"),
            "must not advertise blocked level: {msg}"
        );
        assert!(
            !offered_half.contains("minimal"),
            "must not advertise blocked level: {msg}"
        );
        assert!(
            !msg.contains("unset"),
            "unset is log-only, not a user token: {msg}"
        );
    }

    #[test]
    fn resolve_effort_token_legacy_menu_rejects_none() {
        // supportsReasoningEffort without a server list means the built-in low..xhigh menu
        let state = state_with_meta(Some(serde_json::json!({
            "supportsReasoningEffort": true,
        })));
        assert!(state.resolve_effort_token("none").is_none());
        assert!(state.resolve_effort_token("minimal").is_none());
        assert_eq!(
            state.resolve_effort_token("low"),
            Some(ReasoningEffort::Low)
        );
    }

    #[test]
    fn accepts_images_honors_explicit_meta() {
        assert!(
            !state_with_meta(Some(serde_json::json!({ "acceptsImages": false })))
                .current_model_accepts_images()
        );
        assert!(
            state_with_meta(Some(serde_json::json!({ "acceptsImages": true })))
                .current_model_accepts_images()
        );
        // inputModalities array form.
        assert!(
            state_with_meta(Some(
                serde_json::json!({ "inputModalities": ["text", "image"] })
            ))
            .current_model_accepts_images()
        );
        assert!(
            !state_with_meta(Some(serde_json::json!({ "inputModalities": ["text"] })))
                .current_model_accepts_images()
        );
    }
}
