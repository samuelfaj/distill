// Modified for Distill by Samuel Fajreldines, 2026.
//! A finished tool call reports its result twice: typed in `rawOutput` and as display text in `content`.
//! The text is built from the typed result, so for the results that fill a transcript `updates.jsonl` keeps only the typed one and readers build the text again.

use std::borrow::Cow;

use agent_client_protocol as acp;
use distill_tools::types::output::ToolOutput;
use serde::Deserialize as _;

/// Only for commands and file reads. Those are nearly all of the repeated text, and a distill older than this module shows them from `rawOutput`;
/// it needs the `content` of some others.
fn content_from(raw_output: &serde_json::Value) -> Option<Vec<acp::ToolCallContent>> {
    let kind = raw_output.get("type")?.as_str()?;
    if !matches!(kind, "Bash" | "ReadFile") {
        return None;
    }
    let output = ToolOutput::deserialize(raw_output).ok()?;
    crate::session::acp_conversion::acp_tool_update(&output, "", None, None)?
        .fields
        .content
}

/// True when [`restore_content`] builds exactly the `content` this update carries.
pub(super) fn content_is_derived(update: &acp::SessionUpdate) -> bool {
    let acp::SessionUpdate::ToolCallUpdate(update) = update else {
        return false;
    };
    let fields = &update.fields;
    fields.content.is_some() && fields.raw_output.as_ref().and_then(content_from) == fields.content
}

/// Give a stored result back the text it was written without.
pub(crate) fn restore_content(update: &mut acp::SessionUpdate) {
    if let acp::SessionUpdate::ToolCallUpdate(update) = update
        && update.fields.content.is_none()
    {
        update.fields.content = update.fields.raw_output.as_ref().and_then(content_from);
    }
}

/// [`restore_content`] for readers that hand stored lines on without parsing them.
pub(crate) fn line_with_content(line: &str) -> Cow<'_, str> {
    with_content(line).map_or(Cow::Borrowed(line), Cow::Owned)
}

fn with_content(line: &str) -> Option<String> {
    if !line.contains(r#""sessionUpdate":"tool_call_update""#) {
        return None;
    }
    let mut stored: serde_json::Value = serde_json::from_str(line).ok()?;
    let update = stored.pointer_mut("/params/update")?.as_object_mut()?;
    if update.contains_key("content") {
        return None;
    }
    let content = content_from(update.get("rawOutput")?)?;
    update.insert("content".to_owned(), serde_json::to_value(content).ok()?);
    serde_json::to_string(&stored).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::storage::{SessionUpdate, SessionUpdateEnvelope};
    use distill_tools::types::output::{FileContent, ReadFileOutput, WebFetchOutput};

    const FILE_TEXT: &str = "fn only_once() {}";

    fn read_file_result() -> acp::ToolCallUpdate {
        let output = ToolOutput::ReadFile(ReadFileOutput::FileContent(FileContent {
            content: FILE_TEXT.to_owned(),
            content_concise: None,
            absolute_path: "/work/a.rs".into(),
            offset: None,
            limit: None,
            raw_output: String::new(),
            total_lines: 1,
            extracted_images: Vec::new(),
        }));
        crate::session::acp_conversion::acp_tool_update(&output, "call-1", None, None).unwrap()
    }

    fn stored_line(update: acp::ToolCallUpdate) -> String {
        let notification = acp::SessionNotification::new(
            acp::SessionId::new("s"),
            acp::SessionUpdate::ToolCallUpdate(update),
        );
        let update = SessionUpdate::Acp(Box::new(notification));
        serde_json::to_string(&SessionUpdateEnvelope::from_update(&update).unwrap()).unwrap()
    }

    fn read_back(line: &str) -> acp::ToolCallUpdate {
        let SessionUpdate::Acp(notification) = SessionUpdateEnvelope::from_str(line).unwrap()
        else {
            panic!("an ACP update came back as something else");
        };
        let acp::SessionUpdate::ToolCallUpdate(update) = notification.update else {
            panic!("a tool result came back as something else");
        };
        update
    }

    #[test]
    fn a_result_is_stored_once_and_read_back_whole() {
        let sent = read_file_result();
        let line = stored_line(sent.clone());

        assert_eq!(line.matches(FILE_TEXT).count(), 1);
        assert_eq!(read_back(&line), sent);
        assert_eq!(read_back(&line_with_content(&line)), sent);
        assert!(line_with_content(&line).contains(r#""content":[{"#));
    }

    /// Distill 2.0.97 draws a fetched page from `content` alone and would show an empty one.
    #[test]
    fn text_that_an_older_version_needs_is_kept() {
        let output = ToolOutput::WebFetch(WebFetchOutput::DomainNotAllowed("example.com".into()));
        let sent =
            crate::session::acp_conversion::acp_tool_update(&output, "call-1", None, None).unwrap();
        let line = stored_line(sent.clone());

        assert!(line.contains(r#""content":[{"#));
        assert_eq!(read_back(&line), sent);
    }

    /// In a worktree the two copies name different directories, so neither can stand in for the other.
    #[test]
    fn text_that_differs_from_the_result_is_kept() {
        let mut sent = read_file_result();
        sent.fields.content = Some(vec![acp::ToolCallContent::from(acp::ContentBlock::Text(
            acp::TextContent::new("/another/checkout/a.rs"),
        ))]);
        let line = stored_line(sent.clone());

        assert_eq!(read_back(&line), sent);
        assert_eq!(line_with_content(&line), line);
    }
}
