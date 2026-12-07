// Modified for Distill by Samuel Fajreldines, 2026.
//! The judge as a detached shell command (upstream `lib/review-run.mjs`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::proc::{self, ShellOptions};
use crate::{Fail, jsonfile, review, solo};

fn file(root: &Path, name: &str) -> PathBuf {
    review::rounds::review_dir(root).join(name)
}

fn option_name(id: &str) -> String {
    let id: String = id
        .to_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("X100_OPT_{id}")
}

/// `String(value)` in JavaScript: numbers lose a trailing `.0`, arrays join and objects are opaque.
pub(super) fn option_text(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => {
            crate::verify::mutate::tokenizer::js_number(number.as_f64().unwrap_or(0.0))
        }
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => option_text(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn task_plan(root: &Path, config: &Value) -> review::TaskPlan {
    let total = review::rounds::planned_rounds(root, config.get("review").unwrap_or(&Value::Null));
    let status = review::rounds::round_status(root, total);
    review::TaskPlan {
        slot: status.slot.unwrap_or(total),
        total,
        lens: status.lens.unwrap_or("ship"),
    }
}

/// The environment a judge command reads its settings from.
pub fn review_env(
    root: &Path,
    config: &Value,
    fallback: bool,
    loop_name: Option<&str>,
) -> Result<BTreeMap<String, String>, Fail> {
    let target = review::delegate::helper_target(
        config,
        if fallback { "fallback" } else { "review" },
        if fallback { "fallback judge" } else { "judge" },
    )?;
    if fallback && target.is_none() {
        return Err(Fail::new(
            "No backup judge is set. Set one with `100x config role fallback --model <id> --global`.",
        ));
    }
    let info = match loop_name.filter(|name| !name.is_empty()) {
        Some(name) => Some(review::check_loop_name(root, name)?),
        None => None,
    };
    let options = target
        .as_ref()
        .and_then(|target| target.get("options"))
        .and_then(Value::as_object);
    let non_null = |key: &str| {
        options
            .and_then(|options| options.get(key))
            .filter(|value| !value.is_null())
    };
    let mut env = BTreeMap::new();
    env.insert(
        "X100_MODEL".to_owned(),
        target
            .as_ref()
            .and_then(|target| target.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    );
    env.insert(
        "X100_PROVIDER".to_owned(),
        target
            .as_ref()
            .and_then(|target| target.get("providerInstanceId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    );
    let effort = non_null("effort")
        .or_else(|| non_null("reasoning_effort"))
        .map(option_text)
        .unwrap_or_default();
    env.insert("X100_EFFORT".to_owned(), effort);
    if let Some(options) = options {
        for (id, value) in options {
            env.insert(option_name(id), option_text(value));
        }
    }
    let (task, brief, findings) = match &info {
        Some(info) => (
            review::loop_task(root, &info.name),
            info.ask.clone(),
            info.findings.clone(),
        ),
        None => (
            review::review_task(root, task_plan(root, config)),
            review::rounds::brief_file(root),
            review::rounds::findings_file(root),
        ),
    };
    env.insert("X100_TASK".to_owned(), task);
    env.insert("X100_BRIEF".to_owned(), brief.display().to_string());
    env.insert("X100_FINDINGS".to_owned(), findings.display().to_string());
    env.insert("X100_ROOT".to_owned(), root.display().to_string());
    env.insert(
        "X100_EXIT_FILE".to_owned(),
        file(root, "run.exit").display().to_string(),
    );
    Ok(env)
}

fn recorded_pid(record: &Value) -> Option<u32> {
    record
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
}

/// The judge runs as this user, so a pid this user cannot signal is another process (upstream `alive`).
#[cfg(unix)]
fn can_signal(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 sends nothing; it only asks whether this process may signal the pid.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(not(unix))]
fn can_signal(pid: u32) -> bool {
    proc::process_alive(pid)
}

fn alive(record: &Value) -> bool {
    let Some(pid) = recorded_pid(record) else {
        return false;
    };
    if !can_signal(pid) {
        return false;
    }
    record
        .get("procStart")
        .and_then(Value::as_str)
        .is_none_or(|start| proc::process_start(pid).as_deref() == Some(start))
}

fn read_record(root: &Path) -> Option<Value> {
    let bytes = fs::read(file(root, "run.json")).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

fn parse_at(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

pub fn review_status(root: &Path, now: DateTime<Utc>) -> Value {
    let Some(record) = read_record(root) else {
        return json!({ "state": "none" });
    };
    let started = record
        .get("startedAt")
        .and_then(Value::as_str)
        .and_then(parse_at);
    let minutes = match started {
        Some(started) => {
            json!(((now - started).num_milliseconds() as f64 / 60_000.0).round() as i64)
        }
        None => Value::Null,
    };
    let findings = review::rounds::findings_file(root);
    let findings_bytes = fs::metadata(&findings).map_or(0, |meta| meta.len());
    let mut out = serde_json::Map::new();
    out.insert(
        "pid".to_owned(),
        record.get("pid").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "model".to_owned(),
        record.get("model").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "startedAt".to_owned(),
        record.get("startedAt").cloned().unwrap_or(Value::Null),
    );
    out.insert("minutes".to_owned(), minutes);
    out.insert("findingsBytes".to_owned(), json!(findings_bytes));
    if record.get("stopped") == Some(&Value::Bool(true)) {
        out.insert("state".to_owned(), json!("stopped"));
        return Value::Object(out);
    }
    let exit = file(root, "run.exit");
    if let Ok(bytes) = fs::read(&exit) {
        let code = String::from_utf8_lossy(&bytes);
        let code = code.trim();
        out.insert("state".to_owned(), json!("exited"));
        out.insert(
            "code".to_owned(),
            if code.is_empty() {
                json!(0)
            } else {
                code.parse::<i64>()
                    .map_or(Value::Null, |number| json!(number))
            },
        );
        return Value::Object(out);
    }
    if alive(&record) {
        out.insert("state".to_owned(), json!("running"));
        return Value::Object(out);
    }
    out.insert("state".to_owned(), json!("died"));
    out.insert(
        "note".to_owned(),
        json!("the process is gone and left no exit code"),
    );
    Value::Object(out)
}

/// Starts the configured command in the background and writes the pid record and log.
pub fn start_review(
    root: &Path,
    config: &Value,
    fallback: bool,
    loop_name: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Value, Fail> {
    solo::refuse_when_solo(root, "a judge command")?;
    let command = config
        .get("review")
        .and_then(|review| review.get("command"))
        .and_then(Value::as_str)
        .filter(|command| !command.is_empty())
        .ok_or_else(|| {
            Fail::new(
                "No judge command is set. Set one in the global config, `100x config set review.command \"<command>\" --global`, or use your agent app's own subagent tool. The 100x-setup skill shows the commands.",
            )
        })?;
    if review_status(root, now)
        .get("state")
        .and_then(Value::as_str)
        == Some("running")
    {
        return Err(Fail::new(
            "A judge is already running. Check it with `100x review-run --status`, or end it with `100x review-run --stop`.",
        ));
    }
    let env = review_env(root, config, fallback, loop_name)?;
    review::delegate::check_command(
        command,
        config
            .get("review")
            .and_then(|review| review.get("provider"))
            .filter(|provider| !provider.is_null()),
        if fallback { "fallback judge" } else { "judge" },
        config
            .get("helper")
            .and_then(|helper| helper.get("only"))
            .and_then(Value::as_str),
    )?;
    fs::create_dir_all(review::rounds::review_dir(root))?;
    let _ = fs::remove_file(file(root, "run.exit"));
    let log_path = file(root, "run.log");
    let log = proc::open_log(&log_path)?;
    let script = format!(
        "{command}\nstatus=$?\nprintf '%s' \"$status\" > \"$X100_EXIT_FILE\"\nexit $status"
    );
    let child = proc::spawn_shell(
        &script,
        ShellOptions {
            cwd: Some(root.to_path_buf()),
            env: env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            detached: true,
            stdin: Some(Stdio::null()),
            stdout: Some(Stdio::from(log.try_clone()?)),
            stderr: Some(Stdio::from(log)),
            require_sh: true,
        },
    )?;
    let pid = child.id();
    drop(child);
    let process_start = proc::process_start(pid);
    let record = json!({
        "pid": pid,
        "procStart": process_start,
        "startedAt": review::provenance::iso(now),
        "model": env.get("X100_MODEL").cloned().unwrap_or_default(),
        "role": if fallback { "fallback" } else { "review" },
    });
    jsonfile::write(&file(root, "run.json"), &record)?;
    let mut out = record.as_object().cloned().unwrap_or_default();
    out.insert("log".to_owned(), json!(log_path.display().to_string()));
    out.insert(
        "findings".to_owned(),
        json!(env.get("X100_FINDINGS").cloned().unwrap_or_default()),
    );
    Ok(Value::Object(out))
}

/// Ends the judge this record names, and leaves a pid that was reused alone.
pub fn stop_review(root: &Path, now: DateTime<Utc>) -> Result<Value, Fail> {
    let Some(record) = read_record(root) else {
        return Ok(json!({ "state": "none" }));
    };
    if record.get("stopped") != Some(&Value::Bool(true))
        && !file(root, "run.exit").exists()
        && alive(&record)
        && let Some(pid) = recorded_pid(&record)
    {
        proc::kill_tree(pid);
    }
    let mut stopped = record;
    if let Some(map) = stopped.as_object_mut() {
        map.insert("stopped".to_owned(), Value::Bool(true));
    }
    jsonfile::write(&file(root, "run.json"), &stopped)?;
    let mut status = review_status(root, now);
    if let Some(map) = status.as_object_mut() {
        map.insert("state".to_owned(), Value::String("stopped".to_owned()));
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_record_means_no_judge() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            review_status(temp.path(), Utc::now()),
            json!({"state": "none"})
        );
        assert_eq!(
            stop_review(temp.path(), Utc::now()).expect("stop"),
            json!({"state": "none"})
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pid_this_user_cannot_signal_is_not_the_judge() {
        // pid 1 belongs to root, so a non-root test user gets EPERM from signal 0.
        if unsafe { libc::geteuid() } != 0 {
            assert!(!alive(&json!({"pid": 1})));
        }
    }

    #[test]
    fn a_pid_too_large_for_u32_is_not_running() {
        assert!(!alive(&json!({"pid": 4_294_967_296u64})));
        assert!(!alive(&json!({"pid": 4_294_967_297u64})));
    }

    #[test]
    fn a_byte_that_is_not_utf8_does_not_hide_the_pid_record() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(review::rounds::review_dir(temp.path())).expect("review");
        fs::write(
            file(temp.path(), "run.json"),
            b"{\"pid\": 999999, \"startedAt\": \"2026-11-21T10:00:00Z\", \"model\": \"m\xff\"}\n",
        )
        .expect("record");
        fs::write(file(temp.path(), "run.exit"), "3\n").expect("exit");
        let status = review_status(temp.path(), Utc::now());
        assert_eq!(status["state"], json!("exited"));
        assert_eq!(status["code"], json!(3));
    }

    #[test]
    fn an_exit_file_names_the_code_and_wins_over_a_dead_pid() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(review::rounds::review_dir(temp.path())).expect("review");
        jsonfile::write(
            &file(temp.path(), "run.json"),
            &json!({"pid": 999_999, "startedAt": Utc::now().to_rfc3339(), "model": "m"}),
        )
        .expect("record");
        assert_eq!(
            review_status(temp.path(), Utc::now())["state"],
            json!("died")
        );
        fs::write(file(temp.path(), "run.exit"), "3").expect("exit");
        let status = review_status(temp.path(), Utc::now());
        assert_eq!(status["state"], json!("exited"));
        assert_eq!(status["code"], json!(3));
    }

    #[test]
    fn an_empty_exit_file_is_code_zero_and_garbage_has_no_code() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(review::rounds::review_dir(temp.path())).expect("review");
        fs::write(file(temp.path(), "run.json"), "{}").expect("record");
        fs::write(file(temp.path(), "run.exit"), "").expect("exit");
        let status = review_status(temp.path(), Utc::now());
        assert_eq!(status["state"], json!("exited"));
        assert_eq!(status["code"], json!(0));
        fs::write(file(temp.path(), "run.exit"), "not a number").expect("exit");
        let status = review_status(temp.path(), Utc::now());
        assert_eq!(status["state"], json!("exited"));
        assert_eq!(status["code"], Value::Null);
    }

    #[test]
    fn a_missing_or_bad_started_at_leaves_minutes_null() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(review::rounds::review_dir(temp.path())).expect("review");
        for record in ["{}", r#"{"startedAt":"not a date"}"#] {
            fs::write(file(temp.path(), "run.json"), record).expect("record");
            assert_eq!(
                review_status(temp.path(), Utc::now())["minutes"],
                Value::Null,
                "{record}"
            );
        }
    }

    #[test]
    fn the_environment_carries_the_model_window_and_every_option() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = json!({"review": {"model": "m", "provider": "cursor", "options": {"reasoning_effort": "max", "contextWindow": "300k"}}});
        let env = review_env(temp.path(), &config, false, None).expect("env");
        assert_eq!(env["X100_MODEL"], "m");
        assert_eq!(env["X100_EFFORT"], "max");
        assert_eq!(env["X100_OPT_CONTEXTWINDOW"], "300k");
    }

    #[test]
    fn effort_is_what_upstream_would_stringify() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cases = [
            (json!({"effort": "", "reasoning_effort": "max"}), ""),
            (json!({"reasoning_effort": "max"}), "max"),
            (json!({"effort": null, "reasoning_effort": "max"}), "max"),
            (json!({"EFFORT": "max"}), ""),
            (json!({"effort": "high"}), "high"),
        ];
        for (options, wanted) in cases {
            let config = json!({"review": {"model": "m", "options": options}});
            let env = review_env(temp.path(), &config, false, None).expect("env");
            assert_eq!(env["X100_EFFORT"], wanted, "options {config}");
        }
    }

    #[test]
    fn option_values_stringify_like_javascript() {
        assert_eq!(option_text(&Value::Null), "null");
        assert_eq!(option_text(&json!(true)), "true");
        assert_eq!(option_text(&json!(1.0)), "1");
        assert_eq!(option_text(&json!(0.5)), "0.5");
        assert_eq!(option_text(&json!(0.00001)), "0.00001");
        assert_eq!(option_text(&json!(0.000001)), "0.000001");
        assert_eq!(option_text(&json!(0.0000001)), "1e-7");
        assert_eq!(option_text(&json!(1e21)), "1e+21");
        assert_eq!(option_text(&json!([1, "a", null, true])), "1,a,,true");
        assert_eq!(option_text(&json!({"a": 1})), "[object Object]");
    }

    #[test]
    fn a_fallback_with_no_backup_judge_is_refused_even_under_a_lock() {
        let temp = tempfile::tempdir().expect("tempdir");
        for config in [
            json!({"review": {"model": "m", "fallbackModel": null}, "helper": {"only": null}}),
            json!({
                "review": {"model": "m", "fallbackModel": null},
                "helper": {"only": "muse-wonder-1.0 reasoning_effort=max"}
            }),
        ] {
            let error = review_env(temp.path(), &config, true, None).expect_err("no backup");
            assert!(error.message.contains("No backup judge is set"));
        }
    }

    #[test]
    fn a_non_numeric_exit_code_is_null_not_zero() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(review::rounds::review_dir(temp.path())).expect("review");
        jsonfile::write(
            &file(temp.path(), "run.json"),
            &json!({"pid": 999_999, "startedAt": Utc::now().to_rfc3339(), "model": "m"}),
        )
        .expect("record");
        fs::write(file(temp.path(), "run.exit"), "not a number").expect("exit");
        let status = review_status(temp.path(), Utc::now());
        assert_eq!(status["state"], json!("exited"));
        assert_eq!(status["code"], Value::Null);
    }

    #[test]
    fn an_empty_loop_name_is_no_loop_for_the_environment() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = json!({"review": {"model": "m"}, "helper": {"only": null}});
        assert_eq!(
            review_env(temp.path(), &config, false, Some("")).expect("empty loop"),
            review_env(temp.path(), &config, false, None).expect("no loop")
        );
    }

    #[cfg(unix)]
    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "the re-executed test binary is waited on to completion"
    )]
    fn a_judge_runs_under_the_shell_x100_sh_names() {
        use std::os::unix::fs::PermissionsExt;

        if std::env::var_os("X100_RUNNER_SHELL_TEST").is_some() {
            let root = PathBuf::from(std::env::var_os("X100_RUNNER_ROOT").expect("root"));
            let now = Utc::now();
            let config = json!({"review": {"command": "sleep 30"}});
            start_review(&root, &config, false, None, now).expect("start");
            let marker = PathBuf::from(std::env::var_os("X100_RUNNER_MARKER").expect("marker"));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !marker.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(
                marker.exists(),
                "marker missing under X100_SH={:?}",
                std::env::var("X100_SH")
            );
            stop_review(&root, now).expect("stop");
            return;
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        fs::create_dir_all(root.join(".100x")).expect("state");
        let marker = temp.path().join("shell-used");
        let shell = temp.path().join("sh");
        fs::write(
            &shell,
            format!(
                "#!/bin/sh\nprintf used > \"{}\"\nexec /bin/sh \"$@\"\n",
                marker.display()
            ),
        )
        .expect("shell");
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).expect("mode");
        let status = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "review::runner::tests::a_judge_runs_under_the_shell_x100_sh_names",
                "--nocapture",
            ])
            .env("X100_RUNNER_SHELL_TEST", "1")
            .env("X100_RUNNER_ROOT", &root)
            .env("X100_RUNNER_MARKER", &marker)
            .env("X100_SH", &shell)
            .status()
            .expect("child test");
        assert!(status.success(), "the judge did not run under X100_SH");
        assert!(marker.exists(), "the shell named by X100_SH was not used");
    }
}
