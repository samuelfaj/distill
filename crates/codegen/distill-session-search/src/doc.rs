//! Turns a session record plus its extracted text into an index document.

use std::path::Path;

use crate::fts::{SessionDoc, SessionSearchIndex};
use crate::source::IndexableSession;

pub(crate) fn should_skip_session(updates_path: &Path, max_size: u64) -> bool {
    match std::fs::metadata(updates_path) {
        Ok(meta) => meta.len() > max_size,
        Err(_) => false,
    }
}

#[derive(Debug)]
pub(crate) enum UpsertOutcome {
    Indexed {
        bytes_read: u64,
    },
    /// Content hash matched the existing index entry.
    Unchanged {
        bytes_read: u64,
    },
    /// Nothing to write: the store exposes no updates file.
    NoContent,
}

/// Identifies the title and transcript a row is built from, so a later launch can tell that reading the transcript again would change nothing.
/// Take it before reading the transcript: a line appended meanwhile then leaves a stamp that no longer matches.
pub(crate) fn source_stamp(session: &IndexableSession) -> Option<String> {
    let version = match std::fs::metadata(session.updates_path.as_ref()?) {
        Ok(metadata) => {
            let modified = metadata.modified().ok()?;
            let modified = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
            format!("{}:{}", metadata.len(), modified.as_nanos())
        }
        // Nothing was said in this session yet, so its row holds the title alone
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "none".to_owned(),
        Err(_) => return None,
    };
    Some(format!("{version}:{}", session.title))
}

/// Upsert `doc` unless the stored content hash already matches, and record the `stamp` it was built from.
pub(crate) fn upsert_unless_unchanged(
    index: &SessionSearchIndex,
    doc: &SessionDoc,
    stamp: Option<&str>,
    bytes_read: u64,
) -> Result<UpsertOutcome, rusqlite::Error> {
    let outcome = if let Ok(Some(existing_hash)) = index.get_content_hash(&doc.session_id)
        && existing_hash == doc.content_hash
    {
        UpsertOutcome::Unchanged { bytes_read }
    } else {
        index.upsert_doc(doc)?;
        UpsertOutcome::Indexed { bytes_read }
    };
    if let Some(stamp) = stamp {
        index.set_source_stamp(&doc.session_id, stamp)?;
    }
    Ok(outcome)
}

/// The title is hashed alongside the content so a rename is not deduped away by an unchanged transcript.
pub(crate) fn build_session_doc(session: &IndexableSession, content: String) -> SessionDoc {
    let title = session.title.clone();

    let mut hasher = blake3::Hasher::new();
    hasher.update(title.as_bytes());
    hasher.update(b"\0");
    hasher.update(content.as_bytes());
    let content_hash = hasher.finalize().to_hex().to_string();

    SessionDoc {
        session_id: session.session_id.clone(),
        cwd: session.cwd.clone(),
        updated_at_unix: session.updated_at_unix,
        title,
        content,
        content_hash,
    }
}

#[cfg(test)]
#[path = "doc_tests.rs"]
mod tests;
