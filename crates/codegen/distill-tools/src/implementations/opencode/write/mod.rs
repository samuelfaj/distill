// Modified for Distill by Samuel Fajreldines, 2026.
//! OpenCode `write` tool — writes entire file contents to disk.
//!
//! Creates parent directories as needed and emits `FileWritten` notifications.

use crate::notification::types::FileWritten;

use crate::types::file_read_state::{FileStamp, changed_since_seen, record_seen};
use crate::types::output::{
    SearchReplaceEditContextInformation, SearchReplaceEditDetail, SearchReplaceEditsApplied,
    SearchReplaceOutput,
};
use crate::types::requirements::Expr;
#[allow(unused_imports)]
use crate::types::resources::{
    Cwd, DisplayCwd, FileSystem, NotificationHandle, SharedResources, resolve_model_path,
};
use crate::types::tool::{ToolKind, ToolNamespace};

// ─── Description ─────────────────────────────────────────────────────

const DESCRIPTION: &str = r#"Create or overwrite a file.

- Writing to an existing path replaces the file${%- if tools.by_kind.read %} — read it first with the ${{ tools.by_kind.read }} tool${%- endif %}.
- Parent directories are created for you."#;

// ─── Input ───────────────────────────────────────────────────────────

/// Input for the `write` tool.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct WriteInput {
    /// The absolute path to the file to write.
    pub file_path: String,

    /// The full file content to write.
    pub content: String,
}

// ─── Tool ────────────────────────────────────────────────────────────

/// OpenCode write tool — writes entire file contents to disk.
#[derive(Debug, Default)]
pub struct WriteTool;

type WriteOutput = SearchReplaceOutput;

impl crate::types::tool_metadata::ToolMetadata for WriteTool {
    fn kind(&self) -> ToolKind {
        ToolKind::Write
    }

    fn tool_namespace(&self) -> ToolNamespace {
        ToolNamespace::OpenCode
    }

    fn description_template(&self) -> &str {
        DESCRIPTION
    }

    fn emitted_notifications(&self) -> &'static [&'static str] {
        &["FileWritten"]
    }

    fn requires_expr(&self) -> Expr<crate::types::requirements::ToolRequirement> {
        Expr::True
    }
}

impl distill_tool_runtime::Tool for WriteTool {
    type Args = WriteInput;
    type Output = WriteOutput;

    fn id(&self) -> distill_tool_protocol::ToolId {
        distill_tool_protocol::ToolId::new("write").expect("valid tool id")
    }

    fn description(
        &self,
        _ctx: &::distill_tool_runtime::ListToolsContext,
    ) -> distill_tool_types::ToolDescription {
        distill_tool_types::ToolDescription::new(
            "write",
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

    #[tracing::instrument(name = "tool.write", skip_all)]
    async fn run(
        &self,
        ctx: distill_tool_runtime::ToolCallContext,
        input: WriteInput,
    ) -> Result<WriteOutput, distill_tool_runtime::ToolError> {
        use crate::types::tool_metadata::shared_resources;
        let resources = shared_resources(&ctx)?;

        let (cwd, display_cwd, fs, notification_handle) = {
            let cwd = crate::types::tool_metadata::resolve_cwd(&ctx, &resources).await?;
            let res = resources.lock().await;
            let display_cwd = res.get::<DisplayCwd>().map(|d| d.0.clone());
            let fs = res.require::<FileSystem>()?.0.clone();
            let notification_handle = res.require::<NotificationHandle>()?.0.clone();
            (cwd, display_cwd, fs, notification_handle)
        };
        let tool_call_id = ctx.call_id.as_str().to_owned();

        // Resolve the model-provided path.
        let path = resolve_model_path(&cwd, display_cwd.as_deref(), &input.file_path);

        // Serialize with other mutations of this path for the whole check-and-write.
        let _lock = crate::implementations::editor_infra::lock_paths(&resources, &[&path]).await;

        // ── Check if file exists and read old content ────────────
        let stamp = FileStamp::capture(&path).await;
        let (mut existed, mut old_content) = match fs.read_file(&path).await {
            Ok(bytes) => {
                if changed_since_seen(&resources, &path, &bytes, stamp).await {
                    return Ok(SearchReplaceOutput::InvalidInput(format!(
                        "Error: {} changed since you last read it (modified by another process or session), so it was not overwritten. Read it again, then rewrite it.",
                        path.display()
                    )));
                }
                (true, Some(String::from_utf8_lossy(&bytes).into_owned()))
            }
            Err(_) => (false, None),
        };
        let is_memory_write = match crate::types::memory_v2::write_memory_v2_file(
            &resources,
            &path,
            input.content.as_bytes(),
        )
        .await
        {
            Ok(crate::types::memory_v2::MemoryV2Write::Written { previous_content }) => {
                existed = previous_content.is_some();
                old_content =
                    previous_content.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                true
            }
            Ok(crate::types::memory_v2::MemoryV2Write::Outside) => false,
            Err(error) => {
                return Ok(SearchReplaceOutput::InvalidInput(error));
            }
        };

        // ── Create parent directories if needed ──────────────────
        if !is_memory_write
            && let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                let ce = crate::computer::types::ComputerError::from(e);
                distill_tool_runtime::ToolError::execution(
                    distill_tool_protocol::ToolId::new("write").expect("valid"),
                    ce.to_string(),
                )
            })?;
        }

        // ── Write the file ───────────────────────────────────────
        if !is_memory_write {
            fs.write_file(&path, input.content.as_bytes())
                .await
                .map_err(|e| {
                    distill_tool_runtime::ToolError::execution(
                        distill_tool_protocol::ToolId::new("write").expect("valid"),
                        e.to_string(),
                    )
                })?;
        }

        if !is_memory_write {
            record_seen(
                &resources,
                &path,
                input.content.as_bytes(),
                FileStamp::capture(&path).await,
            )
            .await;
        }

        // ── Send FileWritten notification ────────────────────────
        notification_handle.send_file_written(FileWritten {
            tool_call_id,
            absolute_path: path.clone(),
            content: input.content.clone(),
            previous_content: old_content.clone(),
            is_new_file: !existed,
        });

        let old_string = old_content.unwrap_or_default();
        let new_string = input.content;

        let edits = vec![SearchReplaceEditDetail {
            old_string: old_string.clone(),
            old_line: 1,
            new_string: new_string.clone(),
            new_line: 1,
            context_before: String::new(),
            context_after: String::new(),
            line_prefix: String::new(),
        }];

        let tool_output_for_prompt = if existed {
            format!("Wrote file successfully to {}.", path.display())
        } else {
            format!("The file {} has been created.", path.display())
        };

        // Counter span: lines written (diffed against prior content so an
        // overwrite only counts the lines that actually changed).
        let (lines_added, lines_removed) =
            crate::types::output::line_diff(&old_string, &new_string);
        tracing::info_span!(
            "edit.lines",
            tool_name = "write",
            lines_added = lines_added,
            lines_removed = lines_removed
        )
        .in_scope(|| {});

        Ok(SearchReplaceOutput::EditsApplied(
            SearchReplaceEditsApplied {
                old_string,
                new_string,
                tool_output_for_prompt: tool_output_for_prompt.clone(),
                tool_output_for_prompt_concise: Some(tool_output_for_prompt),
                absolute_path: path,
                edits: SearchReplaceEditContextInformation { details: edits },
                patch: None,
                unicode_normalized: false,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::types::tool_metadata::test_ctx;
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;
    use crate::computer::local::LocalFs;
    use crate::notification::types::ToolNotificationHandle;
    use crate::types::resources::Resources;
    use tempfile::TempDir;

    /// Set up Resources with real filesystem for tests.
    fn test_resources(cwd: &std::path::Path) -> Resources {
        let mut resources = Resources::new();
        resources.insert(Cwd(cwd.to_path_buf()));
        resources.insert(FileSystem(Arc::new(LocalFs)));
        resources.insert(NotificationHandle(ToolNotificationHandle::noop()));
        resources
    }

    // ── Write new file ──────────────────────────────────────────

    #[tokio::test]
    async fn write_new_file_creates_with_correct_content() {
        let tmp = TempDir::new().unwrap();
        let tool = WriteTool;
        let resources = test_resources(tmp.path());
        let shared_resources = resources.into_shared();

        let input = WriteInput {
            file_path: tmp.path().join("new.txt").to_string_lossy().into_owned(),
            content: "hello\nworld\n".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(shared_resources.clone()), input)
                .await
                .unwrap();

        match &result {
            SearchReplaceOutput::EditsApplied(applied) => {
                assert!(applied.tool_output_for_prompt.contains("created"));
            }
            other => panic!("Expected EditsApplied, got {:?}", other),
        }
        let content = std::fs::read_to_string(tmp.path().join("new.txt")).unwrap();
        assert_eq!(content, "hello\nworld\n");
    }

    // ── Overwrite existing file ─────────────────────────────────

    #[tokio::test]
    async fn overwrite_existing_file() {
        let tmp = TempDir::new().unwrap();
        let file_path = tmp.path().join("existing.txt");
        std::fs::write(&file_path, "old content\n").unwrap();

        let tool = WriteTool;
        let resources = test_resources(tmp.path());

        let input = WriteInput {
            file_path: file_path.to_string_lossy().into_owned(),
            content: "new content\n".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input)
                .await
                .unwrap();

        match &result {
            SearchReplaceOutput::EditsApplied(applied) => {
                assert!(applied.tool_output_for_prompt.contains("successfully"));
            }
            other => panic!("Expected EditsApplied, got {:?}", other),
        }
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "new content\n");
    }

    // ── Creates parent directories ──────────────────────────────

    #[tokio::test]
    async fn creates_parent_directories() {
        let tmp = TempDir::new().unwrap();
        let tool = WriteTool;
        let resources = test_resources(tmp.path());

        let nested = tmp.path().join("a/b/c/file.txt");
        let input = WriteInput {
            file_path: nested.to_string_lossy().into_owned(),
            content: "nested\n".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input)
                .await
                .unwrap();

        assert!(matches!(result, SearchReplaceOutput::EditsApplied(_)));
        let content = std::fs::read_to_string(&nested).unwrap();
        assert_eq!(content, "nested\n");
    }

    // ── Stale-write protection ─────────────────────────────────

    async fn run_write(
        shared: &crate::types::resources::SharedResources,
        path: &std::path::Path,
        content: &str,
    ) -> SearchReplaceOutput {
        let input = WriteInput {
            file_path: path.to_string_lossy().into_owned(),
            content: content.to_string(),
        };
        distill_tool_runtime::Tool::run(&WriteTool, test_ctx(shared.clone()), input)
            .await
            .unwrap()
    }

    async fn mark_read(shared: &crate::types::resources::SharedResources, path: &std::path::Path) {
        let stamp = FileStamp::capture(path).await;
        let bytes = std::fs::read(path).unwrap();
        record_seen(shared, path, &bytes, stamp).await;
    }

    #[tokio::test]
    async fn overwrite_is_refused_when_file_changed_since_the_session_read_it() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("shared.txt");
        std::fs::write(&file, "v1\n").unwrap();
        let shared = test_resources(tmp.path()).into_shared();
        mark_read(&shared, &file).await;

        std::fs::write(&file, "edited by another agent\n").unwrap();
        match run_write(&shared, &file, "mine\n").await {
            SearchReplaceOutput::InvalidInput(msg) => {
                assert!(msg.contains("changed since you last read it"), "{msg}");
                assert!(msg.contains("Read it again"), "{msg}");
            }
            other => panic!("expected refusal, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "edited by another agent\n",
            "the other agent's work must survive"
        );
    }

    #[tokio::test]
    async fn overwrite_succeeds_when_file_is_unchanged_since_read() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("same.txt");
        std::fs::write(&file, "v1\n").unwrap();
        let shared = test_resources(tmp.path()).into_shared();
        mark_read(&shared, &file).await;

        let out = run_write(&shared, &file, "v2\n").await;
        assert!(
            matches!(out, SearchReplaceOutput::EditsApplied(_)),
            "{out:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2\n");
    }

    #[tokio::test]
    async fn own_write_counts_as_seen_but_a_later_outside_change_is_refused() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("own.txt");
        let shared = test_resources(tmp.path()).into_shared();

        // New file, then rewrite without any read in between: both are the session's own writes.
        assert!(matches!(
            run_write(&shared, &file, "one\n").await,
            SearchReplaceOutput::EditsApplied(_)
        ));
        assert!(matches!(
            run_write(&shared, &file, "two\n").await,
            SearchReplaceOutput::EditsApplied(_)
        ));

        std::fs::write(&file, "outside change\n").unwrap();
        assert!(matches!(
            run_write(&shared, &file, "three\n").await,
            SearchReplaceOutput::InvalidInput(_)
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "outside change\n");
    }

    #[tokio::test]
    async fn concurrent_writes_to_one_path_wait_for_the_path_lock() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("locked.txt");
        let shared = test_resources(tmp.path()).into_shared();

        let held = crate::implementations::editor_infra::lock_paths(&shared, &[&file]).await;
        let (shared2, file2) = (shared.clone(), file.clone());
        let write = tokio::spawn(async move { run_write(&shared2, &file2, "late\n").await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!write.is_finished(), "write must wait for the held lock");
        assert!(!file.exists());

        drop(held);
        let out = write.await.unwrap();
        assert!(matches!(out, SearchReplaceOutput::EditsApplied(_)));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "late\n");
    }

    // ── Tool metadata ──────────────────────────────────────────

    #[test]
    fn tool_metadata() {
        use crate::types::tool_metadata::ToolMetadata;
        let tool = WriteTool;
        assert_eq!(distill_tool_runtime::Tool::id(&tool).as_str(), "write");
        assert!(matches!(tool.kind(), ToolKind::Write));
        assert!(matches!(tool.tool_namespace(), ToolNamespace::OpenCode));
    }

    // ── Serde roundtrip ────────────────────────────────────────

    #[test]
    fn serde_roundtrip() {
        let json = r#"{"file_path":"/tmp/test.txt","content":"hello world"}"#;
        let input: WriteInput = serde_json::from_str(json).unwrap();
        assert_eq!(input.file_path, "/tmp/test.txt");
        assert_eq!(input.content, "hello world");

        // Serializes back to snake_case
        let serialized = serde_json::to_string(&input).unwrap();
        assert!(serialized.contains("file_path"));
        assert!(!serialized.contains("filePath"));
    }

    // ── Empty content write ────────────────────────────────────

    #[tokio::test]
    async fn empty_content_write() {
        let tmp = TempDir::new().unwrap();
        let tool = WriteTool;
        let resources = test_resources(tmp.path());

        let file_path = tmp.path().join("empty.txt");
        let input = WriteInput {
            file_path: file_path.to_string_lossy().into_owned(),
            content: String::new(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input)
                .await
                .unwrap();

        assert!(matches!(result, SearchReplaceOutput::EditsApplied(_)));
        assert!(file_path.exists());
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert!(content.is_empty());
    }

    // ── Overwrite preserves path in output ─────────────────────

    #[tokio::test]
    async fn overwrite_preserves_path_in_output() {
        let tmp = TempDir::new().unwrap();
        let file_path = tmp.path().join("output_check.txt");
        std::fs::write(&file_path, "old\n").unwrap();

        let tool = WriteTool;
        let resources = test_resources(tmp.path());

        let input = WriteInput {
            file_path: file_path.to_string_lossy().into_owned(),
            content: "new\n".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input)
                .await
                .unwrap();

        match &result {
            SearchReplaceOutput::EditsApplied(applied) => {
                assert!(
                    applied
                        .tool_output_for_prompt
                        .contains(&file_path.display().to_string()),
                    "tool_output_for_prompt should contain the file path: {}",
                    applied.tool_output_for_prompt
                );
                assert_eq!(applied.absolute_path, file_path);
            }
            other => panic!("Expected EditsApplied, got {:?}", other),
        }
    }

    // ── Relative path resolution ───────────────────────────────

    #[tokio::test]
    async fn relative_path_resolution() {
        let tmp = TempDir::new().unwrap();
        let tool = WriteTool;
        let resources = test_resources(tmp.path());

        let input = WriteInput {
            file_path: "subdir/relative.txt".to_string(),
            content: "resolved\n".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input)
                .await
                .unwrap();

        let expected = tmp.path().join("subdir/relative.txt");
        match &result {
            SearchReplaceOutput::EditsApplied(applied) => {
                assert_eq!(applied.absolute_path, expected);
            }
            other => panic!("Expected EditsApplied, got {:?}", other),
        }
        let content = std::fs::read_to_string(&expected).unwrap();
        assert_eq!(content, "resolved\n");
    }

    // ── Missing FileSystem resource ────────────────────────────

    #[tokio::test]
    async fn missing_filesystem_resource() {
        let mut resources = Resources::new();
        resources.insert(Cwd(PathBuf::from("/tmp")));
        resources.insert(NotificationHandle(ToolNotificationHandle::noop()));
        // No FileSystem inserted

        let tool = WriteTool;
        let input = WriteInput {
            file_path: "/tmp/test.txt".to_string(),
            content: "data".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input).await;

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("missing required resource"),
        );
    }

    // ── Missing Cwd resource ───────────────────────────────────

    #[tokio::test]
    async fn missing_cwd_resource() {
        let mut resources = Resources::new();
        resources.insert(FileSystem(Arc::new(LocalFs)));
        resources.insert(NotificationHandle(ToolNotificationHandle::noop()));
        // No Cwd inserted

        let tool = WriteTool;
        let input = WriteInput {
            file_path: "/tmp/test.txt".to_string(),
            content: "data".to_string(),
        };
        let result =
            distill_tool_runtime::Tool::run(&tool, test_ctx(resources.into_shared()), input).await;

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Cwd not available"),
        );
    }

    // ── Notification fields ───────────────────────────────────

    #[test]
    fn notification_fields() {
        // Notification verification requires capturing handle.
        // Covered at integration layer.
    }
}
