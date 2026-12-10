//! Reader for the shared keep registry (`~/.remote-code/kept-resources.json`).
//!
//! Both products read this file; a kept process protects its whole process
//! group, so a reaper must skip any group that contains one. A missing or
//! corrupt file means "nothing kept".

use std::path::PathBuf;
use std::sync::OnceLock;

/// One kept `kind: "process"` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeptProcess {
    pub pid: u32,
    /// Kernel start time in epoch seconds, when the writer recorded it and the
    /// current platform can read it (`None` = match by pid only).
    pub start_time_secs: Option<u64>,
}

/// Registry path: `RC_KEPT_RESOURCES_PATH` when set, else `~/.remote-code/kept-resources.json`.
pub fn registry_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RC_KEPT_RESOURCES_PATH") {
        return Some(PathBuf::from(path));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".remote-code/kept-resources.json"))
}

/// Read every kept process item. Missing file, unreadable file, bad JSON and
/// unknown kinds all yield no items (a corrupt file is reported once).
pub fn kept_processes() -> Vec<KeptProcess> {
    let Some(path) = registry_path() else {
        return Vec::new();
    };
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            warn_once(&format!("cannot read {}: {error}", path.display()));
            return Vec::new();
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => {
            warn_once(&format!("corrupt {}: {error}", path.display()));
            return Vec::new();
        }
    };
    let Some(items) = value.get("items").and_then(|items| items.as_array()) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item.get("kind").and_then(|kind| kind.as_str()) == Some("process"))
        .filter_map(|item| {
            let pid = item.get("pid")?.as_u64()?;
            let pid = u32::try_from(pid).ok()?;
            let start_time_secs = item.get("startTimeSec").and_then(|secs| secs.as_u64());
            Some(KeptProcess {
                pid,
                start_time_secs,
            })
        })
        .collect()
}

/// True when a live kept pid belongs to `pgid`. The kernel start time must
/// match when both sides have one; on platforms without a start-time reader the
/// pid alone decides.
pub fn group_is_kept(pgid: u32) -> bool {
    kept_processes().into_iter().any(|kept| {
        let Some(actual_pgid) = crate::process_group_of(kept.pid) else {
            return false;
        };
        if actual_pgid != pgid {
            return false;
        }
        match (
            kept.start_time_secs,
            crate::process_start_time_secs(kept.pid),
        ) {
            (Some(written), Some(actual)) => written == actual,
            _ => true,
        }
    })
}

fn warn_once(message: &str) {
    static WARNED: OnceLock<()> = OnceLock::new();
    if WARNED.set(()).is_ok() {
        tracing::warn!("keep registry: {message}; treating it as empty");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `RC_KEPT_RESOURCES_PATH` is process-global; keep these tests from
    /// overwriting each other's value while they run in parallel.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn write_registry(path: &std::path::Path, body: &str) {
        std::fs::write(path, body).expect("write registry");
    }

    #[test]
    fn reads_process_items_and_ignores_other_kinds() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "kept-registry-read-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept-resources.json");
        write_registry(
            &path,
            r#"{"version":1,"items":[
                {"id":"a","kind":"process","pid":123,"startTimeSec":456},
                {"id":"b","kind":"container","containerId":"x"},
                {"id":"c","kind":"process","pid":789}
            ]}"#,
        );
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        // SAFETY: ENV_LOCK serializes the tests that read this variable.
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };
        let kept = kept_processes();
        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            kept,
            vec![
                KeptProcess {
                    pid: 123,
                    start_time_secs: Some(456)
                },
                KeptProcess {
                    pid: 789,
                    start_time_secs: None
                }
            ]
        );
    }

    #[test]
    fn missing_or_corrupt_registry_is_empty() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "kept-registry-empty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("missing.json");
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };
        assert!(kept_processes().is_empty());
        write_registry(&path, "{ not json");
        assert!(kept_processes().is_empty());
        write_registry(&path, r#"{"items":"nope"}"#);
        assert!(kept_processes().is_empty());
        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kept_pid_protects_its_group() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "kept-registry-group-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept-resources.json");
        let own_pid = std::process::id();
        write_registry(
            &path,
            &format!(r#"{{"version":1,"items":[{{"kind":"process","pid":{own_pid}}}]}}"#),
        );
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };
        let own_group = crate::process_group_of(own_pid).expect("own pgid");
        assert!(group_is_kept(own_group));
        assert!(!group_is_kept(0), "pgid 0 is never a kept group");
        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The reaper must leave a group alive while a kept pid of that group is
    /// still running.
    #[tokio::test]
    async fn kept_group_survives_scope_kill_all() {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "kept-registry-scope-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept-resources.json");

        let scope = crate::ProcessScope::new();
        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("1000");
        let (mut child, group) = scope.spawn(cmd).expect("spawn sleeper");
        let pid = child.id().expect("sleeper pid");
        write_registry(
            &path,
            &format!(r#"{{"version":1,"items":[{{"kind":"process","pid":{pid}}}]}}"#),
        );
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };

        scope.kill_all();
        // The kill is async; give it time so a broken reaper is not mistaken
        // for a kept survivor.
        drop(guard);
        let mut exited = false;
        for _ in 0..50 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let kept_alive = !exited;
        let _ = child.start_kill();
        drop(group);
        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = child.wait().await;
        assert!(kept_alive, "kill_all must skip a group with a kept pid");
    }
}
