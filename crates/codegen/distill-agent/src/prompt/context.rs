// Modified for Distill by Samuel Fajreldines, 2026.
//! `PromptContext` captures the agent-specific inputs to prompt rendering as a serializable struct.
//! Users can dump it as JSON and inspect individual sections.
//!
//! Rendering is done by `ToolBridge::render_prompt()` which delegates to `TemplateRenderer` in `distill-tools`.
//! This struct does NOT own a render engine; it provides placeholders and discovered sections.
use crate::config::PromptMode;
use crate::prompt::agents_md::{self, AgentConfigFile};
use crate::prompt::caveman::CavemanLevel;
use crate::prompt::ponytail;
use crate::prompt::template::{apply_patch_template, base_template, subagent_template};
use distill_tools::types::skill_discovery_tracker::SkillListingSnapshot;
use serde::de;
use serde::{Deserialize, Serialize};
/// Selects which base template to use for `Extend` mode rendering.
///
/// Built-in variants decrypt the template on demand and never store the plaintext persistently, ensuring it is zeroed after use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TemplateOverride {
    /// Use the standard base template (or subagent template based on audience).
    #[default]
    None,
    /// Use the apply-patch profile prompt template (decrypted on demand).
    Codex,
    /// A caller-provided custom template string.
    Custom(String),
}
/// Backward-compatible deserialization: accepts the new tagged format (`"none"`, `"codex"`, `{"custom": "..."}`).
/// It also accepts the legacy format where `system_prompt` was `Option<String>` (a raw template string).
impl<'de> Deserialize<'de> for TemplateOverride {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = TemplateOverride;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(r#""none", "codex", "cursor", {"custom": "..."}, or a template string"#)
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<TemplateOverride, E> {
                match v {
                    "none" => Ok(TemplateOverride::None),
                    "codex" => Ok(TemplateOverride::Codex),
                    other => Ok(TemplateOverride::Custom(other.to_owned())),
                }
            }
            fn visit_map<M: de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<TemplateOverride, M::Error> {
                match map.next_key::<String>()? {
                    Some(ref k) if k == "custom" => {
                        let val: String = map.next_value()?;
                        Ok(TemplateOverride::Custom(val))
                    }
                    Some(other) => Err(de::Error::unknown_field(&other, &["custom"])),
                    Option::None => Err(de::Error::custom(r#"expected {"custom": "..."}"#)),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}
/// Controls which base template and catalog sections are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PromptAudience {
    /// Top-level interactive session. Full base template, all catalog sections.
    #[default]
    Primary,
    /// Child/subagent session. Compact base template, no persona/subagent catalogs.
    Subagent,
}
use distill_tools::bridge::ToolBridge;
use distill_tools::types::template_renderer::TemplateRenderer;
/// Agent-specific inputs for system prompt rendering.
/// Serializable so users can dump and inspect fields. Rendering goes through `ToolBridge::render_prompt()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptContext {
    /// Schema version for forward-compatible persistence.
    pub version: u32,
    /// Which prompt mode produced this context.
    pub prompt_mode: PromptMode,
    /// Whether this is a primary (parent) or subagent (child) session.
    /// Controls base template choice and catalog section rendering.
    #[serde(default)]
    pub audience: PromptAudience,
    /// Custom body: appended after base template (Extend) or the entire prompt (Full).
    /// `None` means base template only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_body: Option<String>,
    /// Keeps the plan agent's browser-verification requirement when the prompt is rebuilt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_browser_verification: bool,
    /// Which base template to use for `Extend` mode.
    #[serde(default, skip_serializing_if = "is_template_override_none")]
    pub system_prompt: TemplateOverride,
    /// AGENTS.md files discovered during build, in precedence order (repo root to CWD; deeper files override).
    pub agents_md_files: Vec<AgentConfigFile>,
    /// Pre-rendered persona summaries for system prompt injection.
    /// Each entry is a formatted string like:
    /// `- **reviewer** [user]: Writes structured review notes...`
    #[serde(default)]
    pub persona_summaries: Vec<String>,
    /// ISO-8601 UTC timestamp captured at build time.
    pub build_timestamp_utc: String,
    /// Whether the memory system is enabled for this session.
    /// When true, the system prompt includes a `<memory>` section telling the model it can use `memory_search` and `memory_get`.
    #[serde(default)]
    pub memory_enabled: bool,
    /// Whether isolated filesystem-based Memory is enabled.
    #[serde(default)]
    pub memory_v2_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_global_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_workspace_path: Option<String>,
    /// Role instructions to include in the system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_instructions: Option<String>,
    /// Persona instructions to include in the system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona_instructions: Option<String>,
    /// Terse-prose rules rendered as `<output_style>`. `None` renders the default caveman level:
    /// no prompt omits the section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_style: Option<String>,
    /// The worker model delegated work runs on; renders the primary prompt's
    /// `<orchestration>` section. `None` means the main model works alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    /// OS name for the `<user_info>` system prompt block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    /// User's default shell for the `<user_info>` system prompt block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_path: Option<String>,
    /// Model-facing working directory for the `<user_info>` system prompt block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// Current date (`YYYY-MM-DD`) in the user's local timezone, for the `<user_info>` system prompt block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_date: Option<String>,
    /// Whether the agent is running in a non-interactive session (headless / SDK / stdio / generic-ACP).
    #[serde(default)]
    pub is_non_interactive: bool,
    /// Identity in the primary distill system prompt (`You are <label>…`).
    /// Not the UI picker name. Defaults to [`DEFAULT_SYSTEM_PROMPT_LABEL`].
    #[serde(default = "default_system_prompt_label")]
    pub system_prompt_label: String,
}
/// Default identity for the independent coding harness.
pub const DEFAULT_SYSTEM_PROMPT_LABEL: &str = "Distill";
fn default_system_prompt_label() -> String {
    DEFAULT_SYSTEM_PROMPT_LABEL.to_string()
}
fn is_template_override_none(t: &TemplateOverride) -> bool {
    matches!(t, TemplateOverride::None)
}
impl PromptContext {
    /// For `Subagent` audience, applies the same suppression as the render path: persona summaries are cleared.
    /// AGENTS.md is delivered in full, identical to the primary agent.
    pub fn normalize_for_persistence(&mut self) {
        if self.audience != PromptAudience::Subagent {
            return;
        }
        self.persona_summaries.clear();
    }
}
impl Default for PromptContext {
    fn default() -> Self {
        Self {
            version: 1,
            prompt_mode: PromptMode::Extend,
            audience: PromptAudience::default(),
            prompt_body: None,
            include_browser_verification: false,
            system_prompt: TemplateOverride::None,
            agents_md_files: vec![],
            persona_summaries: vec![],
            build_timestamp_utc: chrono::Utc::now().to_rfc3339(),
            memory_enabled: false,
            memory_v2_enabled: false,
            memory_global_path: None,
            memory_workspace_path: None,
            role_instructions: None,
            persona_instructions: None,
            output_style: None,
            worker_model: None,
            os_name: None,
            shell_path: None,
            working_directory: None,
            current_date: None,
            is_non_interactive: false,
            system_prompt_label: default_system_prompt_label(),
        }
    }
}
impl PromptContext {
    /// Format the AGENTS.md section as a `<system-reminder>` block.
    ///
    /// Returns `None` if no AGENTS.md files were discovered.
    pub fn format_agents_md_section(&self) -> Option<String> {
        agents_md::format_agents_md_section(&self.agents_md_files)
    }
    /// AGENTS.md content for injection as a prepended user message.
    ///
    /// - Subagents and primary sessions both get the full block, so a child verifier sees the same project instructions as the main agent.
    pub fn agents_md_user_reminder(&self) -> Option<String> {
        if self.include_browser_verification {
            return None;
        }
        self.format_agents_md_section()
    }
    /// Personas content for injection as a prepended user message.
    /// Returns a `<system-reminder>` wrapping the `<personas>` section. Subagents never get personas.
    pub fn personas_user_reminder(&self) -> Option<String> {
        if self.audience == PromptAudience::Subagent {
            return None;
        }
        let section = self.format_personas_section()?;
        Some(format!("<system-reminder>\n{section}</system-reminder>"))
    }
    /// Always returns `None`: the `persona` parameter was removed from the task tool input, so persona summaries are never injected.
    pub fn format_personas_section(&self) -> Option<String> {
        None
    }
    /// Build the placeholder JSON for template rendering.
    ///
    /// These are the agent-specific values that get merged with the tool context in `TemplateRenderer::render_with_extra()`.
    pub fn placeholders(&self) -> serde_json::Value {
        serde_json::json!({
            "memory_enabled": self.memory_enabled,
            "memory_v2_enabled": self.memory_v2_enabled,
            "memory_global_path": self.memory_global_path.as_deref().unwrap_or(""),
            "memory_workspace_path": self.memory_workspace_path.as_deref().unwrap_or(""),
            "role_instructions": self.role_instructions.as_deref().unwrap_or(""),
            "persona_instructions": self.persona_instructions.as_deref().unwrap_or(""),
            "worker_model": self.worker_model.as_deref().unwrap_or(""),
            "os_name": self.os_name.as_deref().unwrap_or(""),
            "shell_path": self.shell_path.as_deref().unwrap_or(""),
            "working_directory": self.working_directory.as_deref().unwrap_or(""),
            "current_date": self.current_date.as_deref().unwrap_or(""),
            "is_non_interactive": self.is_non_interactive,
            "system_prompt_label": self.system_prompt_label.as_str(),
        })
    }
    /// Render the full system prompt via `ToolBridge`. Tool names are resolved inside the bridge.
    /// Both the base template and `prompt_body` go through MiniJinja so `${{ tools.by_kind.* }}` resolves regardless of prompt mode.
    pub async fn render(&self, tool_bridge: &ToolBridge) -> Option<String> {
        let renderer = tool_bridge.template_renderer_snapshot().await?;
        self.render_with_renderer(&renderer)
    }
    /// [`render`](Self::render), keeping the context the prompt came from so the pair cannot drift apart.
    pub async fn render_paired(self, tool_bridge: &ToolBridge) -> Option<RenderedPrompt> {
        let system_prompt = self.render(tool_bridge).await?;
        Some(RenderedPrompt {
            prompt_context: self,
            system_prompt,
        })
    }
    /// Render the full system prompt from a finalized tool-name renderer.
    ///
    /// Hosts that do not own a [`ToolBridge`] use this path so they still consume the production base-template and prompt-body composition.
    pub fn render_with_renderer(&self, renderer: &TemplateRenderer) -> Option<String> {
        let placeholders = self.placeholders();
        let render = |template: &str| renderer.render_with_extra(template, &placeholders).ok();
        // Each built-in template closes on its per-session values: a subagent's `<user_info>`
        // (workspace path, date), the primary's `<environment>` (worker model, memory roots).
        // Moved after everything else, they leave sibling children, workspaces and configs the
        // longest shared cached prefix.
        let tail_tag = match self.audience {
            PromptAudience::Subagent => "user_info",
            PromptAudience::Primary => "environment",
        };
        let mut per_session_tail = String::new();
        let prompt = match self.prompt_mode {
            PromptMode::Extend => {
                let decrypted;
                let base = match &self.system_prompt {
                    TemplateOverride::Custom(template) => template.as_str(),
                    TemplateOverride::Codex => {
                        decrypted = apply_patch_template();
                        &decrypted
                    }
                    TemplateOverride::None => {
                        decrypted = if self.audience == PromptAudience::Subagent {
                            subagent_template()
                        } else {
                            base_template()
                        };
                        &decrypted
                    }
                };
                let mut prompt = render(base)?;
                if matches!(self.system_prompt, TemplateOverride::None)
                    && prompt.ends_with(&format!("</{tail_tag}>"))
                    && let Some(at) = prompt.rfind(&format!("\n\n<{tail_tag}>"))
                {
                    per_session_tail = prompt.split_off(at);
                }
                if let Some(body) = &self.prompt_body {
                    prompt.push_str("\n\n");
                    prompt.push_str(&render(body).unwrap_or_else(|| body.clone()));
                }
                prompt
            }
            PromptMode::Full => render(self.prompt_body.as_deref().unwrap_or(""))?,
        };
        Some(prompt + &self.always_on_sections() + &per_session_tail)
    }
    /// The sections every prompt carries, appended after the base template and body so a custom
    /// or codex base, a full-mode body and a host that leaves `output_style` unset all get them.
    fn always_on_sections(&self) -> String {
        let style = self
            .output_style
            .clone()
            .unwrap_or_else(|| CavemanLevel::default().instructions());
        format!(
            "\n\n<ponytail>\n{}\n</ponytail>\n\n<output_style>\n{style}\n</output_style>",
            ponytail::instructions(self.audience)
        )
    }
}

fn replace_exact_projection(
    prompt: &str,
    original: &SkillListingSnapshot,
    replacement: &str,
) -> Option<String> {
    let original = original.text.as_str();
    if original.is_empty() || replacement.trim().is_empty() {
        return None;
    }
    let mut matches = prompt.match_indices(original);
    let (start, _) = matches.next()?;
    // An ambiguous duplicate is not safe to rewrite: one copy may be a quoted
    // project instruction rather than the harness-owned catalog.
    if matches.next().is_some() {
        return None;
    }
    let end = start + original.len();
    let mut result = String::with_capacity(prompt.len() + replacement.len());
    result.push_str(&prompt[..start]);
    result.push_str(replacement.trim());
    result.push_str(&prompt[end..]);
    Some(result)
}

/// Replace the exact XML catalog text rendered by the harness. The original
/// is supplied by the trusted renderer, so literal XML in AGENTS.md or user
/// content can never be selected by marker matching.
pub fn replace_agent_skills_section(
    prompt: &str,
    original: &SkillListingSnapshot,
    replacement: &str,
) -> Option<String> {
    if !original
        .text
        .starts_with("<agent_skills>\n<available_skills")
        || !original
            .text
            .ends_with("</available_skills>\n</agent_skills>")
    {
        return None;
    }
    replace_exact_projection(prompt, original, replacement)
}

/// Replace a trusted harness-rendered skill listing while leaving all other
/// prompt text byte-for-byte intact. Unknown or duplicate originals are kept.
pub fn replace_skill_projection(
    prompt: &str,
    original: &SkillListingSnapshot,
    replacement: &str,
) -> Option<String> {
    replace_exact_projection(prompt, original, replacement)
}

/// A system prompt with the [`PromptContext`] it was rendered from; only [`PromptContext::render_paired`] produces one.
pub struct RenderedPrompt {
    prompt_context: PromptContext,
    system_prompt: String,
}
impl RenderedPrompt {
    pub(crate) fn into_parts(self) -> (PromptContext, String) {
        (self.prompt_context, self.system_prompt)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// Test-only lookup: `["k"]` would panic on a missing key, so index through a pointer path.
    fn jp<'a>(v: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
        v.pointer(path).unwrap_or(&serde_json::Value::Null)
    }
    /// Fixed timestamp for deterministic tests.
    const TEST_TIMESTAMP: &str = "2025-06-15T12:00:00+00:00";
    fn test_context() -> PromptContext {
        PromptContext {
            version: 1,
            prompt_mode: PromptMode::Extend,
            audience: PromptAudience::Primary,
            prompt_body: None,
            include_browser_verification: false,
            system_prompt: TemplateOverride::None,
            agents_md_files: vec![],
            persona_summaries: vec![],
            build_timestamp_utc: TEST_TIMESTAMP.to_string(),
            memory_enabled: false,
            memory_v2_enabled: false,
            memory_global_path: None,
            memory_workspace_path: None,
            role_instructions: None,
            persona_instructions: None,
            output_style: None,
            worker_model: None,
            os_name: None,
            shell_path: None,
            working_directory: None,
            current_date: None,
            is_non_interactive: false,
            system_prompt_label: default_system_prompt_label(),
        }
    }
    /// The flagged agents already get the detailed browser rule in the first
    /// user message (`browser_verification::USER_RULE`); a second, shorter copy
    /// in the system prompt only cost tokens on every request.
    #[test]
    fn standard_primary_template_never_repeats_the_browser_verification_rule() {
        let renderer = TemplateRenderer::new(Default::default(), Default::default());
        let mut ctx = test_context();
        ctx.include_browser_verification = true;
        let on = ctx.render_with_renderer(&renderer).unwrap();
        ctx.include_browser_verification = false;
        let off = ctx.render_with_renderer(&renderer).unwrap();
        assert_eq!(on, off, "the flag no longer changes the system prompt");
        assert!(!on.contains("<browser_verification>"));
    }
    #[test]
    fn full_mode_flag_does_not_append_browser_verification() {
        let renderer = TemplateRenderer::new(Default::default(), Default::default());
        let ctx = PromptContext {
            prompt_mode: PromptMode::Full,
            prompt_body: Some("base".into()),
            include_browser_verification: true,
            ..test_context()
        };
        let prompt = ctx.render_with_renderer(&renderer).unwrap();
        assert!(prompt.starts_with("base"));
        assert!(!prompt.contains("<browser_verification>"));
    }
    #[test]
    fn test_json_round_trip() {
        let ctx = test_context();
        let json = serde_json::to_string_pretty(&ctx).unwrap();
        let ctx2: PromptContext = serde_json::from_str(&json).unwrap();
        assert_eq!(ctx.version, ctx2.version);
        assert_eq!(ctx.build_timestamp_utc, ctx2.build_timestamp_utc);
        assert_eq!(ctx.agents_md_files.len(), ctx2.agents_md_files.len());
    }

    #[test]
    fn skill_projection_replaces_only_model_facing_descriptors() {
        let old_catalog = "old catalog entry ".repeat(80);
        let example = "<agent_skills>\n<available_skills description=\"project example\">\n<agent_skill fullPath=\"/example/full\">example</agent_skill>\n</available_skills>\n</agent_skills>";
        let original = SkillListingSnapshot {
            text: format!(
                "<agent_skills>\n<available_skills description=\"harness catalog\">\n<agent_skill fullPath=\"/old/full\">{old_catalog}</agent_skill>\n</available_skills>\n</agent_skills>"
            ),
            skill_count: 1,
        };
        let prompt = format!(
            "<project_instructions>Quoted full catalog:\n{example}</project_instructions>\n<rules>keep this instruction</rules>\n{}\n<user_query>do the task</user_query>",
            original.text
        );
        let replacement = "<agent_skills>\n<available_skills>\n<agent_skill fullPath=\"/new/selected\">selected</agent_skill>\n</available_skills>\n</agent_skills>";
        let narrowed = replace_agent_skills_section(&prompt, &original, replacement).unwrap();
        assert!(narrowed.len() < prompt.len());
        assert!(narrowed.contains("/example/full"));
        assert!(narrowed.contains("keep this instruction"));
        assert!(narrowed.contains("do the task"));
        assert!(narrowed.contains("/new/selected"));
        assert!(!narrowed.contains("/old/full"));

        let legacy_example = "The following skills are available for use:\n\n- example: quoted catalog\n  Absolute path: /example/full";
        let legacy_original = SkillListingSnapshot {
            text: "The following skills are available for use:\n\n- old: full description\n  Absolute path: /old/full".to_owned(),
            skill_count: 1,
        };
        let markdown = format!(
            "<project_instructions>{legacy_example}</project_instructions>\n<system-reminder>\n{}\n\nThe following workflows are available:\n\n- check: keep this too\n</system-reminder>",
            legacy_original.text
        );
        let narrowed = replace_skill_projection(&markdown, &legacy_original, replacement).unwrap();
        assert!(narrowed.contains("/example/full"));
        assert!(narrowed.contains("The following workflows are available:"));
        assert!(narrowed.contains("- check: keep this too"));
        assert!(!narrowed.contains("full description"));

        let unknown_tail =
            "The following skills are available for use:\n\n- old: full description\nunknown text";
        assert!(replace_skill_projection(unknown_tail, &legacy_original, replacement).is_none());
    }

    #[test]
    fn skill_projection_replaces_skill_manager_announcement_only() {
        let mut actual = distill_tools::implementations::skills::types::SkillInfo::default();
        actual.name = "actual-skill".to_owned();
        actual.description = "actual catalog description ".repeat(40);
        actual.path = "/actual/full/SKILL.md".to_owned();

        let mut manager = distill_tools::types::skill_discovery_tracker::SkillManager::new();
        manager.set_xml_format(true);
        manager.seed(None, None, vec![actual], None, None, None);
        let snapshot = manager.listing_snapshot().expect("catalog is listable");
        let (_, effects) = manager.take_pending().expect("baseline announcement");
        let announcement = effects.system_reminder.expect("rendered announcement");
        assert_eq!(snapshot.text, announcement);

        let example = "<agent_skills>\n<available_skills description=\"quoted project example\">\n<agent_skill fullPath=\"/example/full\">example</agent_skill>\n</available_skills>\n</agent_skills>";
        let prompt = format!(
            "<project_instructions>Keep this exact example:\n{example}\nMandatory workflow: never skip review.</project_instructions>\n<user_prefix>{announcement}</user_prefix>\n<user_query>capture the result</user_query>"
        );
        let replacement = "<agent_skills>\n<available_skills>\n<agent_skill fullPath=\"/selected/full\">selected</agent_skill>\n</available_skills>\n</agent_skills>";
        let narrowed = replace_skill_projection(&prompt, &snapshot, replacement)
            .expect("trusted SkillManager listing is present once");

        assert!(narrowed.len() < prompt.len());
        assert!(narrowed.contains("/example/full"));
        assert!(narrowed.contains("Mandatory workflow: never skip review."));
        assert!(narrowed.contains("/selected/full"));
        assert!(!narrowed.contains("/actual/full"));

        let narrowed_xml = replace_agent_skills_section(&prompt, &snapshot, replacement)
            .expect("the actual SkillManager XML snapshot has the trusted envelope");
        assert!(narrowed_xml.contains("/example/full"));
        assert!(narrowed_xml.contains("/selected/full"));
        assert!(!narrowed_xml.contains("/actual/full"));

        let unknown_announcement =
            format!("{announcement}\nMandatory workflow: preserve this unknown announcement.");
        let mismatched_snapshot = SkillListingSnapshot {
            text: format!("{announcement}\nextra source text"),
            skill_count: snapshot.skill_count,
        };
        assert!(
            replace_skill_projection(&unknown_announcement, &mismatched_snapshot, replacement)
                .is_none()
        );
    }

    #[test]
    fn test_json_round_trip_with_agents_md() {
        let mut ctx = test_context();
        ctx.agents_md_files = vec![
            AgentConfigFile {
                file_name: "AGENTS.md".to_string(),
                file_path: "/repo/AGENTS.md".to_string(),
                content: "# Repo instructions".to_string(),
                source: Default::default(),
            },
            AgentConfigFile {
                file_name: "AGENTS.md".to_string(),
                file_path: "/repo/sub/AGENTS.md".to_string(),
                content: "# Sub instructions".to_string(),
                source: Default::default(),
            },
        ];
        let json = serde_json::to_string(&ctx).unwrap();
        let ctx2: PromptContext = serde_json::from_str(&json).unwrap();
        assert_eq!(ctx2.agents_md_files.len(), 2);
        let [first, second] = ctx2.agents_md_files.as_slice() else {
            panic!("expected two agents.md files: {:?}", ctx2.agents_md_files);
        };
        assert_eq!(first.content, "# Repo instructions");
        assert_eq!(second.file_path, "/repo/sub/AGENTS.md");
    }
    #[test]
    fn test_template_override_deserialize_new_format() {
        let v: TemplateOverride = serde_json::from_str(r#""none""#).unwrap();
        assert_eq!(v, TemplateOverride::None);
        let v: TemplateOverride = serde_json::from_str(r#""codex""#).unwrap();
        assert_eq!(v, TemplateOverride::Codex);
        let v: TemplateOverride = serde_json::from_str(r#"{"custom": "my template"}"#).unwrap();
        assert_eq!(v, TemplateOverride::Custom("my template".to_string()));
    }
    #[test]
    fn test_template_override_deserialize_legacy_string() {
        let v: TemplateOverride = serde_json::from_str(r#""You are a coding agent...""#).unwrap();
        assert_eq!(
            v,
            TemplateOverride::Custom("You are a coding agent...".to_string())
        );
    }
    #[test]
    fn test_template_override_round_trip() {
        for original in [
            TemplateOverride::None,
            TemplateOverride::Codex,
            TemplateOverride::Custom("my custom prompt".to_string()),
        ] {
            let json = serde_json::to_string(&original).unwrap();
            let loaded: TemplateOverride = serde_json::from_str(&json).unwrap();
            assert_eq!(original, loaded);
        }
    }
    #[test]
    fn test_prompt_context_legacy_system_prompt_field() {
        let legacy_json = r#"{
            "version": 1,
            "prompt_mode": "extend",
            "os_name": "linux",
            "shell_path": "/bin/bash",
            "working_directory": "/workspace",
            "build_timestamp_utc": "2025-01-01T00:00:00Z",
            "agents_md_files": [],
            "system_prompt": "You are a coding agent running in the CLI."
        }"#;
        let ctx: PromptContext = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(
            ctx.system_prompt,
            TemplateOverride::Custom("You are a coding agent running in the CLI.".to_string())
        );
    }
    #[test]
    fn test_prompt_context_missing_system_prompt_field() {
        let json = r#"{
            "version": 1,
            "prompt_mode": "extend",
            "os_name": "linux",
            "shell_path": "/bin/bash",
            "working_directory": "/workspace",
            "build_timestamp_utc": "2025-01-01T00:00:00Z",
            "agents_md_files": []
        }"#;
        let ctx: PromptContext = serde_json::from_str(json).unwrap();
        assert_eq!(ctx.system_prompt, TemplateOverride::None);
    }
    #[test]
    fn test_placeholders_contains_agent_fields() {
        let ctx = test_context();
        let p = ctx.placeholders();
        assert_eq!(jp(&p, "/memory_enabled"), false);
        assert_eq!(jp(&p, "/memory_v2_enabled"), false);
        assert!(p.get("role_instructions").is_some());
        assert!(p.get("persona_instructions").is_some());
        assert_eq!(jp(&p, "/system_prompt_label"), DEFAULT_SYSTEM_PROMPT_LABEL);
    }
    #[test]
    fn test_placeholders_system_prompt_label_override() {
        let mut ctx = test_context();
        ctx.system_prompt_label = "Grok Internal".into();
        let p = ctx.placeholders();
        assert_eq!(jp(&p, "/system_prompt_label"), "Grok Internal");
    }
    #[test]
    fn test_missing_system_prompt_label_deserializes_to_default() {
        let json = r#"{"version":1,"prompt_mode":"extend","agents_md_files":[],"build_timestamp_utc":"2025-06-15T12:00:00+00:00"}"#;
        let ctx: PromptContext = serde_json::from_str(json).unwrap();
        assert_eq!(ctx.system_prompt_label, DEFAULT_SYSTEM_PROMPT_LABEL);
    }
    #[test]
    fn test_placeholders_includes_all_eight_keys() {
        let mut ctx = test_context();
        ctx.os_name = Some("linux".into());
        ctx.shell_path = Some("/bin/bash".into());
        ctx.working_directory = Some("/workspace".into());
        ctx.current_date = Some("2026-03-26".into());
        ctx.memory_enabled = true;
        ctx.memory_v2_enabled = true;
        ctx.role_instructions = Some("test role".into());
        ctx.persona_instructions = Some("test persona".into());
        let p = ctx.placeholders();
        assert_eq!(jp(&p, "/os_name"), "linux");
        assert_eq!(jp(&p, "/shell_path"), "/bin/bash");
        assert_eq!(jp(&p, "/working_directory"), "/workspace");
        assert_eq!(jp(&p, "/current_date"), "2026-03-26");
        assert_eq!(jp(&p, "/memory_enabled"), true);
        assert_eq!(jp(&p, "/memory_v2_enabled"), true);
        assert_eq!(jp(&p, "/role_instructions"), "test role");
        assert_eq!(jp(&p, "/persona_instructions"), "test persona");
    }
    #[test]
    fn test_placeholders_user_info_defaults_to_empty() {
        let ctx = test_context();
        let p = ctx.placeholders();
        assert_eq!(jp(&p, "/os_name"), "");
        assert_eq!(jp(&p, "/shell_path"), "");
        assert_eq!(jp(&p, "/working_directory"), "");
        assert_eq!(jp(&p, "/current_date"), "");
    }
    #[test]
    fn test_user_info_fields_serialization_round_trip() {
        let mut ctx = test_context();
        ctx.os_name = Some("linux".into());
        ctx.shell_path = Some("/bin/bash".into());
        ctx.working_directory = Some("/workspace/project".into());
        ctx.current_date = Some("2026-03-26".into());
        let json = serde_json::to_string_pretty(&ctx).unwrap();
        assert!(json.contains(r#""os_name": "linux""#));
        assert!(json.contains(r#""shell_path": "/bin/bash""#));
        assert!(json.contains(r#""working_directory": "/workspace/project""#));
        assert!(json.contains(r#""current_date": "2026-03-26""#));
        let ctx2: PromptContext = serde_json::from_str(&json).unwrap();
        assert_eq!(ctx2.os_name.as_deref(), Some("linux"));
        assert_eq!(ctx2.shell_path.as_deref(), Some("/bin/bash"));
        assert_eq!(
            ctx2.working_directory.as_deref(),
            Some("/workspace/project")
        );
        assert_eq!(ctx2.current_date.as_deref(), Some("2026-03-26"));
    }
    #[test]
    fn test_user_info_fields_none_skipped_in_json() {
        let ctx = test_context();
        let json = serde_json::to_string(&ctx).unwrap();
        assert!(!json.contains("os_name"));
        assert!(!json.contains("shell_path"));
        assert!(!json.contains("\"working_directory\""));
        assert!(!json.contains("current_date"));
    }
    #[test]
    fn test_user_info_backward_compat_deserialization() {
        let json = r#"{
            "version": 1,
            "prompt_mode": "extend",
            "build_timestamp_utc": "2025-01-01T00:00:00Z",
            "agents_md_files": []
        }"#;
        let ctx: PromptContext = serde_json::from_str(json).unwrap();
        assert!(ctx.os_name.is_none());
        assert!(ctx.shell_path.is_none());
        assert!(ctx.working_directory.is_none());
        assert!(ctx.current_date.is_none());
    }
    #[test]
    fn test_format_agents_md_section_empty() {
        let ctx = test_context();
        assert!(ctx.format_agents_md_section().is_none());
    }
    #[test]
    fn test_format_agents_md_section_non_empty() {
        let mut ctx = test_context();
        ctx.agents_md_files = vec![AgentConfigFile {
            file_name: "AGENTS.md".to_string(),
            file_path: "/repo/AGENTS.md".to_string(),
            content: "# Instructions".to_string(),
            source: Default::default(),
        }];
        let section = ctx.format_agents_md_section().unwrap();
        assert!(section.contains("# Instructions"));
        assert!(section.contains("<system-reminder>"));
    }
    #[test]
    fn test_format_personas_section_always_none() {
        let mut ctx = test_context();
        ctx.persona_summaries = vec!["- **reviewer** [user]: Meticulous code reviewer".to_string()];
        assert!(
            ctx.format_personas_section().is_none(),
            "persona section is disabled — persona param removed from task tool"
        );
    }
    /// AGENTS.md user reminder must be present for the default template when files are present.
    #[test]
    fn agents_md_user_reminder_included_for_default_template() {
        let mut ctx = test_context();
        ctx.system_prompt = TemplateOverride::None;
        ctx.agents_md_files = vec![AgentConfigFile {
            file_name: "AGENTS.md".to_string(),
            file_path: "/repo/AGENTS.md".to_string(),
            content: "# XYZZY_AGENTS_MD_MARKER".to_string(),
            source: Default::default(),
        }];
        let section = ctx
            .agents_md_user_reminder()
            .expect("default template must include AGENTS.md user reminder when files exist");
        assert!(section.contains("<system-reminder>"));
        assert!(section.contains("XYZZY_AGENTS_MD_MARKER"));
    }
    #[test]
    fn agents_md_user_reminder_suppressed_when_rules_are_in_the_prefix() {
        let mut ctx = test_context();
        ctx.include_browser_verification = true;
        ctx.agents_md_files = vec![AgentConfigFile {
            file_name: "AGENTS.md".to_string(),
            file_path: "/repo/AGENTS.md".to_string(),
            content: "# XYZZY_AGENTS_MD_MARKER".to_string(),
            source: Default::default(),
        }];
        assert!(ctx.agents_md_user_reminder().is_none());
        assert!(ctx.format_agents_md_section().is_some());
    }
    #[test]
    fn personas_user_reminder_always_none() {
        let mut ctx = test_context();
        ctx.persona_summaries = vec!["- **reviewer** [user]: Meticulous code reviewer".to_string()];
        assert!(
            ctx.personas_user_reminder().is_none(),
            "persona reminder is disabled — persona param removed from task tool"
        );
    }
    fn child_general_purpose_context() -> PromptContext {
        use crate::prompt::subagent_prompts;
        PromptContext {
            version: 1,
            prompt_mode: PromptMode::Extend,
            audience: PromptAudience::Subagent,
            prompt_body: Some(subagent_prompts::GENERAL_PURPOSE_PROMPT.to_string()),
            include_browser_verification: false,
            system_prompt: TemplateOverride::None,
            agents_md_files: vec![],
            persona_summaries: vec![
                "- **reviewer** [user]: Code reviewer".to_string(),
                "- **implementer** [user]: Code implementer".to_string(),
            ],
            build_timestamp_utc: TEST_TIMESTAMP.to_string(),
            memory_enabled: true,
            memory_v2_enabled: false,
            memory_global_path: None,
            memory_workspace_path: None,
            role_instructions: None,
            persona_instructions: None,
            output_style: None,
            worker_model: None,
            os_name: None,
            shell_path: None,
            working_directory: None,
            current_date: None,
            is_non_interactive: false,
            system_prompt_label: default_system_prompt_label(),
        }
    }
    #[test]
    fn child_prompt_delivers_full_agents_md() {
        use crate::prompt::agents_md::AgentConfigFile;
        let mut ctx = child_general_purpose_context();
        ctx.agents_md_files = vec![AgentConfigFile {
            file_name: "AGENTS.md".to_string(),
            file_path: "/repo/AGENTS.md".to_string(),
            content: "X".repeat(5000),
            source: Default::default(),
        }];
        assert_eq!(ctx.audience, super::PromptAudience::Subagent);
        let reminder = ctx.agents_md_user_reminder().unwrap();
        assert!(
            reminder.contains(&"X".repeat(5000)),
            "child must receive full AGENTS.md content"
        );
        assert!(
            !reminder.contains("truncated"),
            "child AGENTS.md must not be truncated"
        );
    }
    #[test]
    fn child_prompt_placeholders_include_role_and_persona() {
        let mut ctx = child_general_purpose_context();
        ctx.role_instructions = Some("Follow Rust conventions strictly".into());
        ctx.persona_instructions = Some("You are a meticulous reviewer".into());
        let placeholders = ctx.placeholders();
        assert_eq!(
            placeholders
                .get("role_instructions")
                .and_then(|v| v.as_str()),
            Some("Follow Rust conventions strictly")
        );
        assert_eq!(
            placeholders
                .get("persona_instructions")
                .and_then(|v| v.as_str()),
            Some("You are a meticulous reviewer")
        );
    }
    #[test]
    fn child_prompt_placeholders_empty_role_persona_when_unset() {
        let ctx = child_general_purpose_context();
        let placeholders = ctx.placeholders();
        assert_eq!(
            placeholders
                .get("role_instructions")
                .and_then(|v| v.as_str()),
            Some("")
        );
        assert_eq!(
            placeholders
                .get("persona_instructions")
                .and_then(|v| v.as_str()),
            Some("")
        );
    }
    fn render_subagent_template(ctx: minijinja::Value) -> String {
        let mut env = minijinja::Environment::new();
        env.set_syntax(
            minijinja::syntax::SyntaxConfig::builder()
                .block_delimiters("${%", "%}")
                .variable_delimiters("${{", "}}")
                .comment_delimiters("${#", "#}")
                .build()
                .unwrap(),
        );
        let tmpl = crate::prompt::template::subagent_template();
        env.add_template("prompt", &tmpl).unwrap();
        env.get_template("prompt").unwrap().render(ctx).unwrap()
    }
    fn base_template_ctx() -> minijinja::Value {
        minijinja::context! {
            os_name => "linux",
            shell_path => "/bin/bash",
            working_directory => "/workspace",
            current_date => "2026-03-26",
            memory_enabled => true,
            role_instructions => "",
            persona_instructions => "",
            tools => minijinja::context! {
                by_kind => minijinja::context! {
                    read => "hashline_read",
                    edit => "hashline_edit",
                    search => "hashline_grep",
                    execute => "run_terminal_cmd",
                    background_task_action => "get_task_output",
                    memory_search => "memory_search",
                    memory_get => "memory_get",
                }
            },
        }
    }
    /// A renderer that knows the tool kinds every built-in base template needs.
    fn common_tools_renderer() -> distill_tools::types::template_renderer::TemplateRenderer {
        use distill_tools::types::tool::ToolKind;
        let tools = [
            (ToolKind::Read, "read_file"),
            (ToolKind::Edit, "search_replace"),
            (ToolKind::Execute, "run_terminal_command"),
            (ToolKind::Search, "grep"),
            (ToolKind::List, "list_dir"),
            (ToolKind::Plan, "todo_write"),
            (ToolKind::Skill, "skill"),
            (
                ToolKind::BackgroundTaskAction,
                "get_command_or_subagent_output",
            ),
            (ToolKind::KillTaskAction, "kill_command_or_subagent"),
            (ToolKind::WebSearch, "web_search"),
        ]
        .into_iter()
        .map(|(kind, name)| (kind, name.to_owned()))
        .collect();
        distill_tools::types::template_renderer::TemplateRenderer::new(
            tools,
            std::collections::HashMap::new(),
        )
    }
    /// Terse output and the lazy-developer rules are always on. A section missing from a custom or
    /// codex base, a full-mode body, or a host that leaves `output_style` unset would silently switch
    /// that behavior off for those sessions, so every audience and base must carry both, once.
    #[test]
    fn style_and_ponytail_reach_every_prompt_path_exactly_once() {
        let renderer = common_tools_renderer();
        let caveman = CavemanLevel::Full.instructions();
        for audience in [PromptAudience::Primary, PromptAudience::Subagent] {
            for (mode, base, body) in [
                (PromptMode::Extend, TemplateOverride::None, None),
                (PromptMode::Extend, TemplateOverride::Codex, None),
                (
                    PromptMode::Extend,
                    TemplateOverride::Custom("custom base".to_owned()),
                    Some("custom body"),
                ),
                (PromptMode::Full, TemplateOverride::None, Some("own prompt")),
            ] {
                let context = PromptContext {
                    prompt_mode: mode.clone(),
                    audience,
                    system_prompt: base.clone(),
                    prompt_body: body.map(str::to_owned),
                    ..Default::default()
                };
                let prompt = context.render_with_renderer(&renderer).unwrap();
                let label = format!("{audience:?} {mode:?} {base:?}");
                assert_eq!(prompt.matches("<output_style>\n").count(), 1, "{label}");
                assert!(prompt.contains(&caveman), "{label}");
                assert_eq!(prompt.matches("<ponytail>\n").count(), 1, "{label}");
                assert!(prompt.contains(ponytail::instructions(audience)), "{label}");
                // Only the per-session data block (a subagent's `<user_info>`, the primary's
                // `<environment>`) may follow them (cache sharing).
                let tail = match audience {
                    PromptAudience::Subagent => "\n\n<user_info>",
                    PromptAudience::Primary => "\n\n<environment>",
                };
                let instructions = prompt
                    .rsplit_once(tail)
                    .map_or(prompt.as_str(), |(head, _)| head);
                assert!(
                    instructions.trim_end().ends_with("</output_style>"),
                    "the style rules stay last so they are the most recent instruction: {label}"
                );
            }
        }
    }
    /// Sibling subagents of one type share a cached prefix only up to their first differing byte.
    /// The workspace path and date differ between some siblings, so they close the prompt: the type's
    /// body and the always-on sections stay in the shared prefix ahead of them.
    #[test]
    fn subagent_per_child_values_close_the_system_prompt() {
        let render = |working_directory: &str, current_date: &str| {
            PromptContext {
                audience: PromptAudience::Subagent,
                prompt_body: Some("explore body".to_owned()),
                working_directory: Some(working_directory.to_owned()),
                current_date: Some(current_date.to_owned()),
                ..Default::default()
            }
            .render_with_renderer(&common_tools_renderer())
            .unwrap()
        };
        let first = render("/work/a", "2026-10-05");
        let second = render("/work/b", "2026-10-06");
        let user_info = first.find("\n\n<user_info>").expect("user_info present");
        let shared = first
            .bytes()
            .zip(second.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        assert!(
            shared > user_info,
            "siblings share everything before <user_info>"
        );
        assert!(first.find("explore body").expect("body") < user_info);
        assert!(first.find("</output_style>").expect("style") < user_info);
        assert!(
            first.ends_with("Current Date: 2026-10-05\n</user_info>"),
            "{first}"
        );
        assert_eq!(first.matches("<user_info>").count(), 1);
    }
    /// Sessions in different workspaces, or on different workers, share a cached prefix only up to
    /// their first differing byte. The worker id and memory roots therefore close the primary
    /// prompt, after the always-on sections, and appear nowhere earlier.
    #[test]
    fn primary_per_session_values_close_the_system_prompt() {
        use distill_tools::types::tool::ToolKind;
        let renderer = TemplateRenderer::new(
            [
                (ToolKind::Task, "spawn_subagent".to_owned()),
                (ToolKind::Read, "read_file".to_owned()),
            ]
            .into_iter()
            .collect(),
            std::collections::HashMap::new(),
        );
        let render = |worker: &str, workspace_memory: &str| {
            PromptContext {
                worker_model: Some(worker.to_owned()),
                memory_v2_enabled: true,
                memory_global_path: Some("/home/u/.distill/memory/global".to_owned()),
                memory_workspace_path: Some(workspace_memory.to_owned()),
                ..Default::default()
            }
            .render_with_renderer(&renderer)
            .unwrap()
        };
        let first = render("worker-a", "/home/u/.distill/memory/workspaces/a");
        let second = render("worker-b", "/home/u/.distill/memory/workspaces/b");
        let environment = first
            .find("\n\n<environment>")
            .expect("environment present");
        assert_eq!(
            first.get(..environment),
            second.get(..environment),
            "workspaces and workers share everything before <environment>"
        );
        assert!(first.find("<orchestration>").expect("orchestration") < environment);
        assert!(first.find("\n<memory>\n").expect("memory") < environment);
        assert!(first.find("</output_style>").expect("style") < environment);
        assert!(
            first.ends_with(
                "<environment>\nWorker model: `worker-a`\n\
                 Global memory root: `/home/u/.distill/memory/global`\n\
                 Workspace memory root: `/home/u/.distill/memory/workspaces/a`\n</environment>"
            ),
            "{first}"
        );
        assert_eq!(first.matches("worker-a").count(), 1);
        assert_eq!(first.matches("/memory/workspaces/a").count(), 1);
        assert_eq!(first.matches("\n<environment>\n").count(), 1);
    }
    /// A pinned level replaces the default text, and never adds a second section.
    #[test]
    fn a_chosen_caveman_level_replaces_the_default_text() {
        let context = PromptContext {
            output_style: Some(CavemanLevel::Ultra.instructions()),
            ..Default::default()
        };
        let prompt = context
            .render_with_renderer(&common_tools_renderer())
            .unwrap();
        assert!(prompt.contains("Level ultra"));
        assert!(!prompt.contains("Level full"));
        assert_eq!(prompt.matches("<output_style>\n").count(), 1);
    }
    /// Delegating by default and reviewing the worker need a worker model and a
    /// task tool. Splitting the work into parallel calls needs only the task tool,
    /// so a session without a worker still gets that part, once. A child never
    /// gets either: it is the one doing the delegated work.
    #[test]
    fn orchestration_renders_only_for_a_primary_prompt_with_a_worker_and_the_task_tool() {
        let render_primary = |ctx: minijinja::Value| {
            let mut env = minijinja::Environment::new();
            env.set_syntax(
                minijinja::syntax::SyntaxConfig::builder()
                    .block_delimiters("${%", "%}")
                    .variable_delimiters("${{", "}}")
                    .comment_delimiters("${#", "#}")
                    .build()
                    .unwrap(),
            );
            let tmpl = crate::prompt::template::base_template();
            env.add_template("prompt", &tmpl).unwrap();
            env.get_template("prompt").unwrap().render(ctx).unwrap()
        };
        let ctx = |worker: &str, task: &str| {
            minijinja::context! {
                worker_model => worker,
                tools => minijinja::context! {
                    by_kind => minijinja::context! { task => task, read => "read_file" }
                },
                ..base_template_ctx()
            }
        };
        let on = render_primary(ctx("chatgpt/gpt-6-luna", "spawn_subagent"));
        assert!(on.contains("<orchestration>"));
        assert!(on.contains(
            "The worker model named in <environment> at the end of this prompt costs a small fraction of each of your turns"
        ));
        assert!(
            on.ends_with("\n\n<environment>\nWorker model: `chatgpt/gpt-6-luna`\n</environment>"),
            "the worker id closes the prompt so it never splits the shared prefix: {on}"
        );
        assert_eq!(on.matches("chatgpt/gpt-6-luna").count(), 1);
        assert!(
            on.contains("Delegate by default, small changes included")
                && on.contains("delegate it before reading the code yourself"),
            "the cheap worker gets the work unless it needs judgment"
        );
        assert!(on.contains("Delegate with `spawn_subagent`"));
        assert!(
            on.contains("Launch a lone assignment with `background: false`"),
            "waiting on a lone assignment in the foreground saves the main model a turn"
        );
        assert!(
            on.contains("Write a spec the worker can execute without guessing"),
            "delegated work must come with a precise spec"
        );
        assert!(on.contains("Keep what needs judgment no spec can carry"));
        assert!(
            on.contains("Judgment settles what gets built, never who writes it")
                && on.contains("calls for a sharper spec and a harder review"),
            "judgment and doubt about the worker must not excuse doing delegable work"
        );
        assert!(
            on.contains("An unexplained failure is delegated too, as an investigation"),
            "debugging is many rounds of reading and running: worker work, reviewed by the main model"
        );
        assert!(
            on.contains("stop and report after about 30 model requests"),
            "an assignment sized past the child's report budget comes back unfinished"
        );
        assert!(on.contains("Batch your own diff inspection and any required behavioral checks"));
        assert!(on.contains("Review the actual repository diff independently"));
        assert!(
            on.contains("Reject duplicated or unrequested implementations even when checks pass")
        );
        assert!(on.contains("harness's own diff/status capture after the worker finished"));
        assert!(on.contains(
            "Missing, failed, truncated, or insufficient evidence still requires verification"
        ));
        assert!(on.contains(
            "For larger or security-sensitive changes, run the final behavioral check yourself"
        ));
        assert!(on.contains("Omit optional defaults and nulls"));
        assert!(!render_primary(ctx("", "spawn_subagent")).contains("<orchestration>"));
        assert!(!render_primary(ctx("", "spawn_subagent")).contains("<environment>"));
        assert!(!render_primary(ctx("chatgpt/gpt-6-luna", "")).contains("<orchestration>"));
        assert!(!render_primary(ctx("chatgpt/gpt-6-luna", "")).contains("<environment>"));
        assert!(
            !render_subagent_template(ctx("chatgpt/gpt-6-luna", "spawn_subagent"))
                .contains("<orchestration>")
        );
    }

    /// The parallel-split guidance is about the task tool, not the worker model:
    /// a session with a task tool but no worker still splits, launches in one
    /// message and collects without polling, and the explicit-request rule in
    /// the work policy renders there too. Each sentence renders once.
    #[test]
    fn parallel_work_guidance_needs_only_the_task_tool() {
        let render_primary = |ctx: minijinja::Value| {
            let mut env = minijinja::Environment::new();
            env.set_syntax(
                minijinja::syntax::SyntaxConfig::builder()
                    .block_delimiters("${%", "%}")
                    .variable_delimiters("${{", "}}")
                    .comment_delimiters("${#", "#}")
                    .build()
                    .unwrap(),
            );
            let tmpl = crate::prompt::template::base_template();
            env.add_template("prompt", &tmpl).unwrap();
            env.get_template("prompt").unwrap().render(ctx).unwrap()
        };
        let ctx = |worker: &str, task: &str| {
            minijinja::context! {
                worker_model => worker,
                tools => minijinja::context! {
                    by_kind => minijinja::context! {
                        task => task,
                        read => "read_file",
                        background_task_action => "get_command_or_subagent_output"
                    }
                },
                ..base_template_ctx()
            }
        };
        for worker in ["", "chatgpt/gpt-6-luna"] {
            let prompt = render_primary(ctx(worker, "spawn_subagent"));
            assert!(
                prompt.contains("<parallel_work>"),
                "worker={worker}: {prompt}"
            );
            for text in [
                "is part of the requested outcome",
                "Honor a requested count of N agents by launching N",
                "Do not do the delegated parts yourself",
                "overrides execution-mode delegation limits",
                "Split the work once, at the start",
                "Launch every part that is ready in one message as parallel `spawn_subagent` calls",
                "Launch dependent parts in the next batch. Never poll.",
                "Give each assignment one question or one target",
                "stop and report after about 30 model requests",
                "Give each file one owner per batch",
                "each with `isolation: worktree`",
                "run one combined check yourself after the batch",
                "write it once to a scratch file outside the repository",
            ] {
                assert_eq!(
                    prompt.matches(text).count(),
                    1,
                    "worker={worker}, once expected: {text}\n{prompt}"
                );
            }
            // The work-policy rule owns the explicit-request promise; the split
            // mechanics live in <parallel_work> only, so neither repeats.
            assert_eq!(
                prompt.matches("in one message").count(),
                1,
                "worker={worker}\n{prompt}"
            );
            assert_eq!(
                prompt.matches("Split the work").count(),
                1,
                "worker={worker}\n{prompt}"
            );
        }
        assert!(!render_primary(ctx("chatgpt/gpt-6-luna", "")).contains("<parallel_work>"));
    }
    #[test]
    fn child_rendered_prompt_includes_memory_section() {
        let rendered = render_subagent_template(base_template_ctx());
        assert!(
            rendered.contains("<memory>"),
            "should contain <memory> section"
        );
        assert!(
            rendered.contains("memory_search"),
            "should reference memory_search"
        );
    }
    #[test]
    fn child_rendered_prompt_includes_user_info_block() {
        let rendered = render_subagent_template(base_template_ctx());
        assert!(rendered.contains("OS: linux"), "should contain OS value");
        assert!(
            rendered.contains("Shell: /bin/bash"),
            "should contain Shell value"
        );
        assert!(
            rendered.contains("Workspace Path: /workspace"),
            "should contain Workspace Path value"
        );
        assert!(
            rendered.contains("Current Date: 2026-03-26"),
            "should contain Current Date value"
        );
    }
    #[test]
    fn child_rendered_prompt_places_user_info_after_stable_body() {
        let ctx = minijinja::context! {
            os_name => "linux",
            shell_path => "/bin/bash",
            working_directory => "/workspace",
            current_date => "2026-03-26",
            memory_enabled => false,
            role_instructions => "Follow Rust conventions",
            persona_instructions => "You are a code reviewer",
            tools => minijinja::context! {
                by_kind => minijinja::context! {
                    read => "hashline_read",
                    execute => "run_terminal_cmd",
                    background_task_action => "get_task_output",
                }
            },
        };
        let rendered = render_subagent_template(ctx);
        let user_info = rendered.find("<user_info>").expect("user_info present");
        for stable in [
            "<project_instructions_spec>",
            "</project_instructions_spec>",
            "<background_tasks>",
            "<role-instructions>",
            "<persona>",
        ] {
            let at = rendered.find(stable).expect(stable);
            assert!(at < user_info, "{stable} must precede <user_info>");
        }
        assert!(
            rendered.trim_end().ends_with("</user_info>"),
            "user_info must close the prompt"
        );
    }
    #[test]
    fn child_rendered_prompt_includes_project_instructions_like_main_agent() {
        let rendered = render_subagent_template(base_template_ctx());
        assert!(
            rendered.contains("<project_instructions_spec>"),
            "subagent must include project_instructions_spec"
        );
    }
    #[test]
    fn child_rendered_prompt_includes_role_and_persona_sections() {
        let ctx = minijinja::context! {
            os_name => "linux",
            shell_path => "/bin/bash",
            working_directory => "/workspace",
            current_date => "2026-03-26",
            memory_enabled => false,
            role_instructions => "Follow Rust conventions",
            persona_instructions => "You are a code reviewer",
            tools => minijinja::context! {
                by_kind => minijinja::context! {
                    read => "hashline_read",
                    edit => "hashline_edit",
                    search => "hashline_grep",
                    execute => "run_terminal_cmd",
                    background_task_action => "get_task_output",
                }
            },

        };
        let rendered = render_subagent_template(ctx);
        assert!(rendered.contains("<role-instructions>"));
        assert!(rendered.contains("Follow Rust conventions"));
        assert!(rendered.contains("<persona>"));
        assert!(rendered.contains("You are a code reviewer"));
        assert!(
            !rendered.contains("<memory>"),
            "memory should be absent when disabled"
        );
    }
    #[test]
    fn child_rendered_prompt_has_background_tasks_when_execute_available() {
        let rendered = render_subagent_template(base_template_ctx());
        assert!(
            rendered.contains("<background_tasks>"),
            "should include background_tasks section when execute tool exists"
        );
    }
    #[test]
    fn child_rendered_prompt_has_code_change_rules_when_edit_available() {
        let rendered = render_subagent_template(base_template_ctx());
        assert!(
            rendered.contains("<making_code_changes>"),
            "should include making_code_changes when edit tools are available"
        );
        assert!(
            rendered.contains("</making_code_changes>"),
            "making_code_changes section should be properly closed"
        );
    }
    #[test]
    fn child_rendered_prompt_omits_background_tasks_without_execute() {
        let ctx = minijinja::context! {
            os_name => "linux",
            shell_path => "/bin/bash",
            working_directory => "/workspace",
            current_date => "2026-03-26",
            memory_enabled => false,
            role_instructions => "",
            persona_instructions => "",
            tools => minijinja::context! {
                by_kind => minijinja::context! {
                    read => "hashline_read",
                    edit => "hashline_edit",
                    search => "hashline_grep",
                }
            },
        };
        let rendered = render_subagent_template(ctx);
        assert!(
            !rendered.contains("<background_tasks>"),
            "background_tasks should be absent without execute tool"
        );
    }
    #[test]
    fn child_rendered_prompt_omits_code_change_rules_without_edit_tools() {
        let ctx = minijinja::context! {
            os_name => "linux",
            shell_path => "/bin/bash",
            working_directory => "/workspace",
            current_date => "2026-03-26",
            memory_enabled => false,
            role_instructions => "",
            persona_instructions => "",
            tools => minijinja::context! {
                by_kind => minijinja::context! {
                    read => "hashline_read",
                    search => "hashline_grep",
                    execute => "run_terminal_cmd",
                    background_task_action => "get_task_output",
                }
            },

        };
        let rendered = render_subagent_template(ctx);
        assert!(
            !rendered.contains("<making_code_changes>"),
            "read-only agents should not see code change rules"
        );
        assert!(rendered.contains("<tool_calling>"));
        assert!(rendered.contains("<background_tasks>"));
        assert!(rendered.contains("<formatting>"));
    }
    #[test]
    fn rendered_prompt_size_read_only() {
        let ctx = minijinja::context! {
            os_name => "linux",
            shell_path => "/bin/bash",
            working_directory => "/workspace",
            current_date => "2026-03-26",
            memory_enabled => false,
            role_instructions => "",
            persona_instructions => "",
            tools => minijinja::context! {
                by_kind => minijinja::context! {
                    read => "hashline_read",
                    search => "hashline_grep",
                    execute => "run_terminal_cmd",
                    background_task_action => "get_task_output",
                }
            },

        };
        let rendered = render_subagent_template(ctx);
        let full = render_subagent_template(base_template_ctx());
        assert!(
            rendered.len() < full.len(),
            "read-only prompt ({}) should be smaller than general-purpose ({})",
            rendered.len(),
            full.len()
        );
    }
    #[test]
    fn test_prompt_body_none_skipped_in_json() {
        let ctx = test_context();
        let json = serde_json::to_string(&ctx).unwrap();
        assert!(
            !json.contains("prompt_body"),
            "prompt_body should be skipped when None"
        );
    }
    #[test]
    fn test_prompt_body_some_included_in_json() {
        let mut ctx = test_context();
        ctx.prompt_body = Some("custom body".to_string());
        let json = serde_json::to_string(&ctx).unwrap();
        assert!(
            json.contains("prompt_body"),
            "prompt_body should be included when Some"
        );
    }
    /// Verify that AGENTS.md file paths rewritten to the display cwd are rendered into the system prompt correctly.
    /// When `AgentConfigFile.file_path` uses the display path, the rendered `## From:` line must not contain the overlay/worktree path.
    #[test]
    fn test_agents_md_paths_use_display_cwd_in_rendered_section() {
        let display_path = "/home/user/my-project";
        let overlay_path = "/root/.grok/worktrees/my-project/ab-123-a-overlay";
        let ctx = PromptContext {
            agents_md_files: vec![AgentConfigFile {
                file_name: "AGENTS.md".to_string(),
                file_path: format!("{display_path}/AGENTS.md"),
                content: "# Project rules".to_string(),
                source: Default::default(),
            }],
            ..test_context()
        };
        let section = ctx.format_agents_md_section().unwrap();
        assert!(
            section.contains(&format!("## From: {display_path}/AGENTS.md")),
            "rendered AGENTS section must show the display path"
        );
        assert!(
            !section.contains(overlay_path),
            "rendered AGENTS section must not contain the overlay path"
        );
    }
    #[test]
    fn built_in_prompts_do_not_contain_user_info_block() {
        let gp = super::super::subagent_prompts::GENERAL_PURPOSE_PROMPT;
        let explore = super::super::subagent_prompts::EXPLORE_PROMPT;
        let plan = super::super::subagent_prompts::PLAN_PROMPT;
        assert!(
            !gp.contains("OS: linux"),
            "prompt text should not contain actual OS value"
        );
        assert!(
            !explore.contains("OS: linux"),
            "prompt text should not contain actual OS value"
        );
        assert!(
            !plan.contains("Shell: /bin/bash"),
            "prompt text should not contain actual Shell value"
        );
    }
    #[test]
    fn all_prompts_reference_tool_templates() {
        let gp = super::super::subagent_prompts::GENERAL_PURPOSE_PROMPT;
        let explore = super::super::subagent_prompts::EXPLORE_PROMPT;
        let plan = super::super::subagent_prompts::PLAN_PROMPT;
        for (name, prompt) in [
            ("general-purpose", gp),
            ("explore", explore),
            ("plan", plan),
        ] {
            assert!(
                prompt.contains("${{ tools.by_kind."),
                "{name} prompt should reference tool template variables"
            );
        }
    }
    #[test]
    fn normalize_clears_persona_summaries_for_subagent() {
        let mut ctx = child_general_purpose_context();
        ctx.persona_summaries = vec!["- **reviewer**: Reviews code".to_string()];
        assert!(!ctx.persona_summaries.is_empty());
        ctx.normalize_for_persistence();
        assert!(
            ctx.persona_summaries.is_empty(),
            "persona summaries must be cleared for subagent"
        );
    }
    #[test]
    fn normalize_preserves_full_agents_md_for_subagent() {
        let mut ctx = child_general_purpose_context();
        ctx.agents_md_files = vec![super::super::agents_md::AgentConfigFile {
            file_name: "AGENTS.md".to_string(),
            file_path: "/repo/AGENTS.md".to_string(),
            content: "X".repeat(5000),
            source: Default::default(),
        }];
        ctx.normalize_for_persistence();
        assert_eq!(
            ctx.agents_md_files
                .first()
                .map(|f| f.content.chars().count()),
            Some(5000),
            "AGENTS content must be preserved in full for subagents (no cap)"
        );
    }
    #[test]
    fn normalize_preserves_short_agents_md() {
        let mut ctx = child_general_purpose_context();
        ctx.agents_md_files = vec![super::super::agents_md::AgentConfigFile {
            file_name: "AGENTS.md".to_string(),
            file_path: "/repo/sub/AGENTS.md".to_string(),
            content: "Short rules".to_string(),
            source: Default::default(),
        }];
        ctx.normalize_for_persistence();
        assert_eq!(
            ctx.agents_md_files.first().map(|f| f.content.as_str()),
            Some("Short rules")
        );
    }
    #[test]
    fn normalize_preserves_role_and_persona_instructions() {
        let mut ctx = child_general_purpose_context();
        ctx.role_instructions = Some("Follow Rust conventions".to_string());
        ctx.persona_instructions = Some("You are a code reviewer".to_string());
        ctx.normalize_for_persistence();
        assert_eq!(
            ctx.role_instructions.as_deref(),
            Some("Follow Rust conventions")
        );
        assert_eq!(
            ctx.persona_instructions.as_deref(),
            Some("You are a code reviewer")
        );
    }
    #[test]
    fn normalize_is_noop_for_primary() {
        let mut ctx = test_context();
        ctx.persona_summaries = vec!["- **reviewer**: Reviews code".to_string()];
        ctx.normalize_for_persistence();
        assert!(
            !ctx.persona_summaries.is_empty(),
            "primary must keep persona summaries"
        );
    }
}
