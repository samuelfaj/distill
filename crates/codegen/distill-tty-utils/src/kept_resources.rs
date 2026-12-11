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

/// One process item as written by [`keep_process`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptItem {
    pub id: String,
    pub pid: u32,
    pub start_time_secs: Option<u64>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub reason: String,
    pub owner_session_id: Option<String>,
    pub kept_at: String,
}

/// Record `pid` as kept. Returns the item written.
///
/// `reason` must quote the user's request to keep it. The file is rewritten
/// atomically (temp file + rename, mode 0600); unknown top-level fields and
/// unknown item kinds survive the rewrite. A corrupt existing file is renamed
/// to `<name>.corrupt-<unix secs>` first.
pub fn keep_process(
    pid: u32,
    reason: &str,
    owner_session_id: Option<&str>,
) -> std::io::Result<KeptItem> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "keep reason must not be empty",
        ));
    }
    let path = registry_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "cannot resolve keep registry path",
        )
    })?;
    let mut root =
        read_for_update(&path)?.unwrap_or_else(|| serde_json::json!({ "version": 1, "items": [] }));
    let object = root.as_object_mut().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "registry root is not an object",
        )
    })?;
    object.entry("version").or_insert(serde_json::json!(1));
    let items = object
        .entry("items")
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "registry items is not an array",
            )
        })?;

    let start_time_secs = crate::process_start_time_secs(pid);
    let item = KeptItem {
        id: uuid::Uuid::new_v4().to_string(),
        pid,
        start_time_secs,
        command: command_for(pid),
        cwd: None,
        reason: reason.to_owned(),
        owner_session_id: owner_session_id.map(str::to_owned),
        kept_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };

    items.retain(|existing| {
        if existing.get("kind").and_then(|kind| kind.as_str()) != Some("process")
            || existing.get("pid").and_then(|pid| pid.as_u64()) != Some(u64::from(pid))
        {
            return true;
        }
        let existing_start = existing.get("startTimeSec").and_then(|secs| secs.as_u64());
        existing_start != start_time_secs
    });
    items.push(item_to_value(&item));
    write_registry(&path, &root)?;
    Ok(item)
}

/// Remove a kept process by registry id or pid. Returns `true` when removed.
pub fn release(id_or_pid: &str) -> std::io::Result<bool> {
    let needle = id_or_pid.trim();
    if needle.is_empty() {
        return Ok(false);
    }
    let Some(path) = registry_path() else {
        return Ok(false);
    };
    let Some(mut root) = read_for_update(&path)? else {
        return Ok(false);
    };
    let Some(items) = root.get_mut("items").and_then(|items| items.as_array_mut()) else {
        return Ok(false);
    };
    let before = items.len();
    items.retain(|item| {
        if item.get("kind").and_then(|kind| kind.as_str()) != Some("process") {
            return true;
        }
        let id_matches = item.get("id").and_then(|id| id.as_str()) == Some(needle);
        let pid_matches = item
            .get("pid")
            .and_then(|pid| pid.as_u64())
            .is_some_and(|pid| pid.to_string() == needle);
        !(id_matches || pid_matches)
    });
    let removed = items.len() != before;
    if removed {
        write_registry(&path, &root)?;
    }
    Ok(removed)
}

/// Every process item currently in the registry.
pub fn list() -> Vec<KeptItem> {
    let Some(path) = registry_path() else {
        return Vec::new();
    };
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(_) => return Vec::new(),
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(items) = value.get("items").and_then(|items| items.as_array()) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item.get("kind").and_then(|kind| kind.as_str()) == Some("process"))
        .filter_map(item_from_value)
        .collect()
}

fn item_to_value(item: &KeptItem) -> serde_json::Value {
    serde_json::json!({
        "id": item.id,
        "kind": "process",
        "pid": item.pid,
        "startTimeSec": item.start_time_secs,
        "command": item.command,
        "cwd": item.cwd,
        "reason": item.reason,
        "ownerSessionId": item.owner_session_id,
        "keptAt": item.kept_at,
    })
}

fn item_from_value(item: &serde_json::Value) -> Option<KeptItem> {
    let pid = u32::try_from(item.get("pid")?.as_u64()?).ok()?;
    let string = |key: &str| {
        item.get(key)
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    };
    Some(KeptItem {
        id: string("id")?,
        pid,
        start_time_secs: item.get("startTimeSec").and_then(|secs| secs.as_u64()),
        command: string("command"),
        cwd: string("cwd"),
        reason: string("reason").unwrap_or_default(),
        owner_session_id: string("ownerSessionId"),
        kept_at: string("keptAt").unwrap_or_default(),
    })
}

/// Read the registry for a rewrite. Missing file -> `None`. A corrupt file is
/// renamed aside so the rewrite cannot silently discard unknown data.
fn read_for_update(path: &std::path::Path) -> std::io::Result<Option<serde_json::Value>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(value) => Ok(Some(value)),
        Err(_) => {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "kept-resources.json".to_owned());
            let corrupt = path.with_file_name(format!("{name}.corrupt-{secs}"));
            std::fs::rename(path, &corrupt)?;
            tracing::warn!(
                "keep registry was corrupt; moved {} to {}",
                path.display(),
                corrupt.display()
            );
            Ok(None)
        }
    }
}

fn write_registry(path: &std::path::Path, root: &serde_json::Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "kept-resources.json".to_owned()),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let body = serde_json::to_vec_pretty(root)?;
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        std::io::Write::write_all(&mut file, &body)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn command_for(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let command = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!command.is_empty()).then_some(command)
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
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };
        keep_process(
            pid,
            "user asked to keep the dev server",
            Some("test-session"),
        )
        .expect("keep sleeper");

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

    fn temp_registry(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "kept-registry-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept-resources.json");
        (dir, path)
    }

    #[test]
    fn writer_round_trip_preserves_unknown_data() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, path) = temp_registry("write");
        write_registry(
            &path,
            r#"{"version":1,"future":{"keep":true},"items":[
                {"id":"c","kind":"container","containerId":"abc"},
                {"id":"old","kind":"process","pid":1,"reason":"old","custom":"stay"}
            ]}"#,
        );
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };

        let item = keep_process(
            std::process::id(),
            "  user asked to keep the dev server  ",
            Some("sess-1"),
        )
        .expect("keep process");
        assert_eq!(item.reason, "user asked to keep the dev server");
        assert_eq!(item.owner_session_id.as_deref(), Some("sess-1"));

        let listed = list();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|entry| entry.pid == item.pid));
        assert!(listed.iter().any(|entry| entry.pid == 1));

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["future"]["keep"], true);
        let items = raw["items"].as_array().unwrap();
        assert!(items.iter().any(|entry| entry["kind"] == "container"));
        assert!(
            items
                .iter()
                .any(|entry| entry["pid"] == 1 && entry["custom"] == "stay"),
            "unknown fields on an unrelated item must survive"
        );

        assert!(release(&item.pid.to_string()).expect("release"));
        assert!(!release(&item.pid.to_string()).expect("release missing"));
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["items"].as_array().unwrap().len(), 2);
        assert!(
            raw["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["pid"] == 1)
        );

        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_registry_is_renamed_before_rewrite() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, path) = temp_registry("corrupt");
        write_registry(&path, "{ not json");
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };

        keep_process(std::process::id(), "user asked", None).expect("keep process");

        let renamed = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(renamed, "corrupt registry must be moved aside");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&raw).is_ok());

        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_reason_is_refused() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, path) = temp_registry("empty-reason");
        let previous = std::env::var_os("RC_KEPT_RESOURCES_PATH");
        unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", &path) };

        let error = keep_process(std::process::id(), "   ", None).expect_err("empty reason");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!path.exists(), "a refused keep must not write the registry");

        match previous {
            Some(value) => unsafe { std::env::set_var("RC_KEPT_RESOURCES_PATH", value) },
            None => unsafe { std::env::remove_var("RC_KEPT_RESOURCES_PATH") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
