// Modified for Distill by Samuel Fajreldines, 2026.
//! The folder that holds one finished run's own files (upstream `lib/run-dir.mjs`).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn run_id_in(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join("finished.json")).ok()?;
    let marker: Value = serde_json::from_str(&text).ok()?;
    marker
        .get("runId")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// A project's `.100x` is the run folder until the project starts another run. The
/// earlier run's files then move to `.100x/archive/<time>`, and the `finished.json`
/// inside names the run.
pub fn run_dir(entry: &Value) -> PathBuf {
    let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
    let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
    let state = Path::new(path).join(".100x");
    let live = run_id_in(&state);
    if live.as_deref() == Some(id) {
        return state;
    }
    let archive = state.join("archive");
    let mut moved: Vec<PathBuf> = fs::read_dir(&archive)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let moved_len = moved.len();
    moved.sort();
    moved.reverse();
    let found = moved
        .into_iter()
        .find(|dir| run_id_in(dir).as_deref() == Some(id));
    if let Some(found) = found {
        return found;
    }
    if live.is_some() || moved_len > 0 {
        return archive.join(format!("gone-{id}"));
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn finished(dir: &Path, id: &str) {
        fs::create_dir_all(dir).expect("dir");
        fs::write(
            dir.join("finished.json"),
            json!({ "runId": id }).to_string(),
        )
        .expect("marker");
    }

    #[test]
    fn the_live_folder_is_the_run_when_it_names_it_and_an_archived_folder_when_it_does_not() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        let live = project.join(".100x");
        finished(&live, "new");
        let older = live.join("archive/20260101T000000Z");
        finished(&older, "old");
        assert_eq!(run_dir(&json!({ "id": "new", "path": project })), live);
        assert_eq!(run_dir(&json!({ "id": "old", "path": project })), older);
        assert_eq!(
            run_dir(&json!({ "id": "gone", "path": project })),
            live.join("archive/gone-gone")
        );
    }

    #[test]
    fn a_projects_first_run_keeps_the_live_folder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        let live = project.join(".100x");
        fs::create_dir_all(&live).expect("dir");
        assert_eq!(run_dir(&json!({ "id": "first", "path": project })), live);
    }
}
