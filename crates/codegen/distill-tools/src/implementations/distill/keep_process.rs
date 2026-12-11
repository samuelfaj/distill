// Modified for Distill by Samuel Fajreldines, 2026.
//! Keep-process tools: protect a process this session started from automatic
//! cleanup. See `distill_tty_utils::kept_resources` for the shared registry.
use crate::types::tool::{ToolKind, ToolNamespace};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct KeepProcessInput {
    /// PID of a process this session started.
    pid: u32,
    /// Why it must keep running. Quote the user's own words asking for it.
    reason: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KeptProcessOutput {
    id: String,
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_time_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_session_id: Option<String>,
    kept_at: String,
}

impl From<distill_tty_utils::kept_resources::KeptItem> for KeptProcessOutput {
    fn from(item: distill_tty_utils::kept_resources::KeptItem) -> Self {
        Self {
            id: item.id,
            pid: item.pid,
            start_time_secs: item.start_time_secs,
            command: item.command,
            cwd: item.cwd,
            reason: item.reason,
            owner_session_id: item.owner_session_id,
            kept_at: item.kept_at,
        }
    }
}

impl distill_tool_runtime::ToolOutput for KeptProcessOutput {}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ReleaseKeptProcessInput {
    /// Registry id or pid to release.
    id_or_pid: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ReleaseKeptProcessOutput {
    pub released: bool,
}

impl distill_tool_runtime::ToolOutput for ReleaseKeptProcessOutput {}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ListKeptProcessesInput {}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ListKeptProcessesOutput {
    pub processes: Vec<KeptProcessOutput>,
}

impl distill_tool_runtime::ToolOutput for ListKeptProcessesOutput {}

#[derive(Debug, Default)]
pub struct KeepProcessTool;

impl crate::types::tool_metadata::ToolMetadata for KeepProcessTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Other
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::Distill
    }

    fn description_template(&self) -> &str {
        "Keep one process this session started from automatic cleanup. Only use this when the user explicitly asks to keep a process (for example a dev server). The reason must quote the user's own words asking for it. The pid must belong to a process this session started; unrelated processes are refused."
    }
}

impl distill_tool_runtime::Tool for KeepProcessTool {
    type Args = KeepProcessInput;
    type Output = KeptProcessOutput;

    fn id(&self) -> distill_tool_protocol::ToolId {
        distill_tool_protocol::ToolId::new("keep_process").expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::distill_tool_runtime::ListToolsContext,
    ) -> distill_tool_types::ToolDescription {
        distill_tool_types::ToolDescription::new(
            "keep_process",
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> distill_tool_protocol::ToolCapabilities {
        distill_tool_protocol::ToolCapabilities {
            is_read_only: false,
            tool_scope: Some(distill_tool_protocol::ToolScope::Write),
            ..Default::default()
        }
    }

    #[tracing::instrument(name = "tool.keep_process", skip_all, fields(pid = input.pid))]
    async fn run(
        &self,
        ctx: distill_tool_runtime::ToolCallContext,
        input: KeepProcessInput,
    ) -> Result<KeptProcessOutput, distill_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;
        let resources = shared_resources(&ctx)?;
        let reason = input.reason.trim();
        if reason.is_empty() {
            return Err(distill_tool_runtime::ToolError::invalid_arguments(
                "reason must quote the user's own words asking to keep the process",
            ));
        }
        let (backend, owner_session_id) = {
            let res = resources.lock().await;
            (
                res.require::<crate::types::resources::Terminal>()?
                    .0
                    .clone(),
                res.get::<crate::types::resources::OwnerSessionId>()
                    .map(|owner| owner.0.clone()),
            )
        };
        if !backend.owns_process(input.pid).await {
            return Err(distill_tool_runtime::ToolError::invalid_arguments(format!(
                "pid {} is not a process this session started; only session-owned processes can be kept",
                input.pid
            )));
        }
        distill_tty_utils::kept_resources::keep_process(
            input.pid,
            reason,
            owner_session_id.as_deref(),
        )
        .map(KeptProcessOutput::from)
        .map_err(|error| {
            distill_tool_runtime::ToolError::execution(
                distill_tool_protocol::ToolId::new("keep_process").expect("valid"),
                format!("could not write keep registry: {error}"),
            )
        })
    }
}

#[derive(Debug, Default)]
pub struct ReleaseKeptProcessTool;

impl crate::types::tool_metadata::ToolMetadata for ReleaseKeptProcessTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Other
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::Distill
    }

    fn description_template(&self) -> &str {
        "Release a kept process by registry id or pid so automatic cleanup can stop it again. Returns released: false when no matching kept process exists."
    }
}

impl distill_tool_runtime::Tool for ReleaseKeptProcessTool {
    type Args = ReleaseKeptProcessInput;
    type Output = ReleaseKeptProcessOutput;

    fn id(&self) -> distill_tool_protocol::ToolId {
        distill_tool_protocol::ToolId::new("release_kept_process").expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::distill_tool_runtime::ListToolsContext,
    ) -> distill_tool_types::ToolDescription {
        distill_tool_types::ToolDescription::new(
            "release_kept_process",
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> distill_tool_protocol::ToolCapabilities {
        distill_tool_protocol::ToolCapabilities {
            is_read_only: false,
            tool_scope: Some(distill_tool_protocol::ToolScope::Write),
            ..Default::default()
        }
    }

    #[tracing::instrument(name = "tool.release_kept_process", skip_all, fields(id_or_pid = %input.id_or_pid))]
    async fn run(
        &self,
        _ctx: distill_tool_runtime::ToolCallContext,
        input: ReleaseKeptProcessInput,
    ) -> Result<ReleaseKeptProcessOutput, distill_tool_runtime::ToolError> {
        let released =
            distill_tty_utils::kept_resources::release(&input.id_or_pid).map_err(|error| {
                distill_tool_runtime::ToolError::execution(
                    distill_tool_protocol::ToolId::new("release_kept_process").expect("valid"),
                    format!("could not update keep registry: {error}"),
                )
            })?;
        Ok(ReleaseKeptProcessOutput { released })
    }
}

#[derive(Debug, Default)]
pub struct ListKeptProcessesTool;

impl crate::types::tool_metadata::ToolMetadata for ListKeptProcessesTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Other
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::Distill
    }

    fn description_template(&self) -> &str {
        "List processes currently kept from automatic cleanup."
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

impl distill_tool_runtime::Tool for ListKeptProcessesTool {
    type Args = ListKeptProcessesInput;
    type Output = ListKeptProcessesOutput;

    fn id(&self) -> distill_tool_protocol::ToolId {
        distill_tool_protocol::ToolId::new("list_kept_processes").expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::distill_tool_runtime::ListToolsContext,
    ) -> distill_tool_types::ToolDescription {
        distill_tool_types::ToolDescription::new(
            "list_kept_processes",
            crate::types::tool_metadata::ToolMetadata::sanitized_description_template(self),
        )
    }

    fn capabilities(&self) -> distill_tool_protocol::ToolCapabilities {
        distill_tool_protocol::ToolCapabilities {
            is_read_only: true,
            tool_scope: Some(distill_tool_protocol::ToolScope::Read),
            ..Default::default()
        }
    }

    #[tracing::instrument(name = "tool.list_kept_processes", skip_all)]
    async fn run(
        &self,
        _ctx: distill_tool_runtime::ToolCallContext,
        _input: ListKeptProcessesInput,
    ) -> Result<ListKeptProcessesOutput, distill_tool_runtime::ToolError> {
        let processes =
            distill_tty_utils::kept_resources::list()
                .map_err(|error| {
                    let path = distill_tty_utils::kept_resources::registry_file_path()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "unknown path".to_owned());
                    distill_tool_runtime::ToolError::execution(
                        distill_tool_protocol::ToolId::new("list_kept_processes").expect("valid"),
                        format!(
                            "The keep registry at {path} cannot be read ({error}). Kept processes cannot be determined, and automatic cleanup of detached processes is paused until the file is fixed or deleted."
                        ),
                    )
                })?
                .into_iter()
                .map(KeptProcessOutput::from)
                .collect();
        Ok(ListKeptProcessesOutput { processes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::local::LocalTerminalBackend;
    use crate::computer::local::SearchShadowConfig;
    use crate::computer::types::{TaskKind, TerminalBackend, TerminalRunRequest};
    use crate::types::resources::{Resources, Terminal};
    use distill_tool_runtime::Tool;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    fn make_request(command: &str) -> TerminalRunRequest {
        TerminalRunRequest {
            command: command.to_string(),
            working_directory: PathBuf::from("/tmp"),
            env: HashMap::new(),
            timeout: Duration::from_secs(30),
            output_byte_limit: 10_000,
            output_file: std::env::temp_dir().join(format!(
                "keep-process-test-{}-{}.out",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            notification_handle: crate::notification::types::ToolNotificationHandle::noop(),
            tool_call_id: "test".to_string(),
            display_command: None,
            auto_background_on_timeout: false,
            foreground_block_budget: None,
            kind: TaskKind::Bash,
            owner_session_id: None,
            description: None,
        }
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // test: unrelated sleeper must stay outside the session scope
    fn owns_process_tracks_backend_children_only() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let scope = crate::util::ProcessScope::new();
            let backend = LocalTerminalBackend::new_local_with_scope(
                SearchShadowConfig::default(),
                scope.clone(),
                None,
            );
            let result = backend
                .run(make_request("nohup sleep 600 >/dev/null 2>&1 & echo $!"))
                .await
                .expect("spawn detached sleeper");
            let pid: u32 = result
                .combined_output
                .lines()
                .last()
                .and_then(|line| line.trim().parse().ok())
                .unwrap_or_else(|| panic!("no pid in output: {:?}", result.combined_output));
            assert!(backend.owns_process(pid).await);

            let mut unrelated = tokio::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .expect("spawn unrelated sleeper");
            let unrelated_pid = unrelated.id().expect("unrelated pid");
            assert!(!backend.owns_process(unrelated_pid).await);

            let _ = unrelated.start_kill();
            let _ = unrelated.wait().await;
            scope.kill_all();
        });
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    #[allow(clippy::disallowed_methods)] // test: foreign sleeper is deliberately unmanaged
    fn keep_refuses_empty_reason_and_foreign_pid() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "keep-tool-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept-resources.json");
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let scope = crate::util::ProcessScope::new();
            let backend: Arc<dyn crate::computer::types::TerminalBackend> =
                Arc::new(LocalTerminalBackend::new_local_with_scope(
                    SearchShadowConfig::default(),
                    scope.clone(),
                    None,
                ));
            let mut resources = Resources::new();
            resources.insert(Terminal(backend));
            let mut ctx = distill_tool_runtime::ToolCallContext::default();
            ctx.insert(resources.into_shared());

            let empty = KeepProcessTool
                .run(
                    ctx.clone(),
                    KeepProcessInput {
                        pid: std::process::id(),
                        reason: "  ".to_string(),
                    },
                )
                .await
                .expect_err("empty reason must be refused");
            assert!(format!("{empty:?}").contains("reason"), "{empty:?}");

            let mut foreign = std::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .expect("spawn unrelated sleeper");
            let foreign_pid = foreign.id();
            let refused = KeepProcessTool
                .run(
                    ctx,
                    KeepProcessInput {
                        pid: foreign_pid,
                        reason: "user asked".to_string(),
                    },
                )
                .await
                .expect_err("foreign pid must be refused");
            assert!(
                format!("{refused:?}").contains("not a process this session started"),
                "{refused:?}"
            );
            assert!(!path.exists(), "refused keeps must not write the registry");

            let _ = foreign.kill();
            let _ = foreign.wait();
            scope.kill_all();
        });

        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
