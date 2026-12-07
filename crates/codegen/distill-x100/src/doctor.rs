// Modified for Distill by Samuel Fajreldines, 2026.
//! Health of what 100x needs on this machine.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::shots::{browser, cdp};
use crate::{CmdResult, Ctx, args, cli, config, embedded};

pub const USAGE: &str = "
100x doctor [--quiet] [--json] [--deep]

Checks git on PATH, the global folder, the skills Distill extracts, the settings, the judge, a browser for
`100x shots`, and the signing key. --quiet prints only warnings and failures. --json keeps every check.
--deep also checks the embedded skills and launches the browser once. Exit code 1 when anything fails.
";

const JUDGE_PICKS: &str = "Distill picks it: [subagents.models] x100-judge, else code-reviewer, else this chat's model (a self-review)";
const BROWSERS: &str = "Google Chrome, Google Chrome Canary, Chromium, Microsoft Edge and Brave in the macOS application folders, google-chrome, google-chrome-stable, chromium, chromium-browser, microsoft-edge and brave-browser on PATH, and the Windows install folders";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub status: Status,
    pub detail: String,
    pub fix: Option<String>,
}

impl Check {
    fn new(name: &str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            status,
            detail: detail.into(),
            fix: None,
        }
    }

    fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

/// The machine-dependent lookups, so tests do not need git or a browser.
#[derive(Clone, Copy)]
pub struct Probes {
    pub git: fn() -> Option<String>,
    pub browser: fn() -> Option<PathBuf>,
    pub launch: fn(&Path) -> Result<(), String>,
}

impl Default for Probes {
    fn default() -> Self {
        Self {
            git: git_version,
            browser: browser::find_browser,
            launch: launch_browser,
        }
    }
}

fn git_version() -> Option<String> {
    let output = Command::new("git").arg("--version").output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn launch_browser(path: &Path) -> Result<(), String> {
    let options = cdp::LaunchOptions { sound: true };
    let mut running = cdp::Browser::launch(path, &options).map_err(|error| error.message)?;
    let mut page = running.new_page().map_err(|error| error.message)?;
    page.goto("about:blank", 30_000)
        .map_err(|error| error.message)
}

fn git_check(probes: &Probes) -> Check {
    match (probes.git)() {
        Some(version) if !version.is_empty() => Check::new("git", Status::Ok, version),
        _ => Check::new("git", Status::Fail, "git was not found on PATH")
            .with_fix("Install git. 100x commits and reads history, so it needs git."),
    }
}

fn home_check(global: &Path) -> Check {
    let writable = fs::create_dir_all(global).and_then(|()| {
        let file = global.join(format!(".doctor-{}", std::process::id()));
        fs::write(&file, "100x doctor\n")?;
        fs::remove_file(&file)
    });
    match writable {
        Ok(()) => Check::new(
            "home",
            Status::Ok,
            format!("{} is writable", global.display()),
        ),
        Err(error) => Check::new(
            "home",
            Status::Fail,
            format!("{} is not writable: {error}", global.display()),
        )
        .with_fix("Make that folder writable, or set X100_HOME to one that is."),
    }
}

fn skills_check(global: &Path) -> Check {
    let skill = global.join("skills/100x/SKILL.md");
    let version = global.join("skills/.distill-x100-version");
    let hash = embedded::content_hash();
    if skill.is_file() && fs::read_to_string(&version).is_ok_and(|text| text.trim() == hash) {
        return Check::new(
            "skills",
            Status::Ok,
            format!("{} is current", skill.display()),
        );
    }
    let detail = if skill.is_file() {
        format!("{} does not match this build", version.display())
    } else {
        format!("{} is missing", skill.display())
    };
    Check::new("skills", Status::Warn, detail)
        .with_fix("Distill extracts them when a session starts.")
}

fn problems_text(problems: &[&config::Problem]) -> String {
    problems
        .iter()
        .map(|problem| format!("{}: {}", problem.path, problem.message))
        .collect::<Vec<_>>()
        .join(" ")
}

fn settings_check(loaded: &Result<config::Loaded, crate::Fail>) -> Check {
    let loaded = match loaded {
        Err(error) => {
            return Check::new("settings", Status::Fail, error.message.clone())
                .with_fix("Fix the settings file, then run `100x doctor` again.");
        }
        Ok(loaded) => loaded,
    };
    let errors: Vec<_> = loaded
        .problems
        .iter()
        .filter(|problem| problem.level == "error")
        .collect();
    if !errors.is_empty() {
        return Check::new("settings", Status::Fail, problems_text(&errors))
            .with_fix("Fix the settings file, then run `100x doctor` again.");
    }
    let warnings: Vec<_> = loaded
        .problems
        .iter()
        .filter(|problem| problem.level == "warn")
        .collect();
    if !warnings.is_empty() {
        return Check::new("settings", Status::Warn, problems_text(&warnings));
    }
    Check::new("settings", Status::Ok, "the settings load and validate")
}

fn review_value(loaded: &Result<config::Loaded, crate::Fail>) -> Option<Value> {
    loaded
        .as_ref()
        .ok()
        .and_then(|loaded| loaded.effective.get("review"))
        .cloned()
}

fn judge_check(loaded: &Result<config::Loaded, crate::Fail>) -> Check {
    let Some(review) = review_value(loaded) else {
        return Check::new(
            "judge",
            Status::Warn,
            "the settings do not load, so the judge cannot be read",
        )
        .with_fix("Fix the settings file, then run `100x doctor` again.");
    };
    if review.get("enabled").and_then(Value::as_bool) == Some(false) {
        return Check::new("judge", Status::Warn, "the judge is off")
            .with_fix("Set `review.enabled` to true to have the work judged.");
    }
    let command = review.get("command").and_then(Value::as_str);
    let model = review.get("model").and_then(Value::as_str);
    if let Some(command) = command {
        return Check::new(
            "judge",
            Status::Ok,
            format!("the judge is a command: {command}"),
        );
    }
    if let Some(model) = model {
        return Check::new("judge", Status::Ok, format!("the judge is {model}"));
    }
    Check::new("judge", Status::Ok, JUDGE_PICKS)
}

fn browser_check(probes: &Probes) -> Check {
    match (probes.browser)() {
        Some(path) => Check::new("browser", Status::Ok, path.display().to_string()),
        None => Check::new(
            "browser",
            Status::Warn,
            format!(
                "no Chrome-family browser found. Looked for {BROWSERS}. Set X100_BROWSER to one"
            ),
        )
        .with_fix("Install a Chrome-family browser, or set X100_BROWSER to one."),
    }
}

fn validate_check(problems: Vec<String>) -> Check {
    if problems.is_empty() {
        return Check::new("validate", Status::Ok, "the embedded skills are sound");
    }
    Check::new("validate", Status::Fail, problems.join("; "))
        .with_fix("Fix the skill files, then run `100x doctor --deep` again.")
}

fn launch_check(path: Option<PathBuf>, probes: &Probes) -> Check {
    let Some(path) = path else {
        return Check::new("browser launch", Status::Warn, "no browser to launch");
    };
    match (probes.launch)(&path) {
        Ok(()) => Check::new(
            "browser launch",
            Status::Ok,
            format!("headless {} rendered a page", path.display()),
        ),
        Err(error) => Check::new("browser launch", Status::Warn, error),
    }
}

fn signing_key_check(global: &Path) -> Check {
    let file = global.join("audit.key");
    if !file.exists() {
        return Check::new(
            "signing key",
            Status::Ok,
            "no signing key yet; 100x makes one when it first signs",
        );
    }
    let valid = fs::read_to_string(&file).is_ok_and(|text| {
        let text = text.trim();
        text.len() == 64 && text.chars().all(|byte| byte.is_ascii_hexdigit())
    });
    if valid {
        return Check::new(
            "signing key",
            Status::Ok,
            format!("{} is readable", file.display()),
        );
    }
    Check::new(
        "signing key",
        Status::Fail,
        format!(
            "the signing key in {} is damaged: move it aside and 100x makes a new one",
            file.display()
        ),
    )
}

fn checks(cwd: &Path, global: &Path, deep: bool, probes: &Probes) -> Vec<Check> {
    let loaded = config::load(cwd, global);
    let mut checks = vec![
        git_check(probes),
        home_check(global),
        skills_check(global),
        settings_check(&loaded),
        judge_check(&loaded),
        browser_check(probes),
    ];
    if deep {
        checks.push(validate_check(cli::validate_problems()));
        checks.push(launch_check((probes.browser)(), probes));
    }
    checks.push(signing_key_check(global));
    checks
}

fn format_check(check: &Check) -> String {
    let line = format!(
        "{:<4} {:<26} {}",
        check.status.as_str(),
        check.name,
        check.detail
    );
    match &check.fix {
        Some(fix) if check.status != Status::Ok => {
            format!("{line}\n{}fix: {fix}", " ".repeat(31))
        }
        _ => line,
    }
}

fn present(checks: &[Check]) -> (Vec<&Check>, Vec<&Check>, String) {
    let first: Vec<&Check> = checks
        .iter()
        .filter(|check| check.name == "judge" && check.status != Status::Ok)
        .collect();
    let rows: Vec<&Check> = checks
        .iter()
        .filter(|check| !(check.name == "judge" && check.status != Status::Ok))
        .collect();
    let count = |status: Status| checks.iter().filter(|check| check.status == status).count();
    let tally = format!(
        "{} fail, {} warn, {} ok.",
        count(Status::Fail),
        count(Status::Warn),
        count(Status::Ok)
    );
    (first, rows, tally)
}

fn json_row(check: &Check) -> Value {
    let mut row = json!({
        "name": &check.name,
        "status": check.status.as_str(),
        "detail": &check.detail,
    });
    if let Some(fix) = &check.fix {
        row["fix"] = json!(fix);
    }
    row
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    run_with(ctx, argv, &Probes::default())
}

fn run_with(ctx: &mut Ctx<'_>, argv: &[String], probes: &Probes) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[("quiet", false), ("json", false), ("deep", false)],
        false,
    )?;
    let checks = checks(&ctx.cwd, &ctx.global, parsed.flag("deep"), probes);
    if parsed.flag("json") {
        let rows: Vec<Value> = checks.iter().map(json_row).collect();
        ctx.say(serde_json::to_string_pretty(&rows).unwrap_or_default());
    } else {
        let (first, rows, tally) = present(&checks);
        if !first.is_empty() {
            let lines: Vec<String> = first.iter().map(|check| format_check(check)).collect();
            ctx.say(format!("Read this first\n{}\n", lines.join("\n")));
        }
        for check in rows {
            if parsed.flag("quiet") && check.status == Status::Ok {
                continue;
            }
            ctx.say(format_check(check));
        }
        ctx.say(format!("\n{tally}"));
    }
    Ok(i32::from(
        checks.iter().any(|check| check.status == Status::Fail),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_git() -> Option<String> {
        Some("git version 2.50.0".to_owned())
    }

    fn no_git() -> Option<String> {
        None
    }

    fn a_browser() -> Option<PathBuf> {
        Some(PathBuf::from("/opt/chrome"))
    }

    fn no_browser() -> Option<PathBuf> {
        None
    }

    fn launch_ok(_path: &Path) -> Result<(), String> {
        Ok(())
    }

    fn launch_fail(_path: &Path) -> Result<(), String> {
        Err("the browser exited at once".to_owned())
    }

    fn probes() -> Probes {
        Probes {
            git: ok_git,
            browser: a_browser,
            launch: launch_ok,
        }
    }

    fn global(temp: &tempfile::TempDir) -> PathBuf {
        temp.path().join("home")
    }

    fn current_skills(global: &Path) {
        std::fs::create_dir_all(global.join("skills/100x")).expect("skills");
        std::fs::write(global.join("skills/100x/SKILL.md"), "skill\n").expect("skill");
        std::fs::write(
            global.join("skills/.distill-x100-version"),
            crate::embedded::content_hash(),
        )
        .expect("version");
    }

    fn status(checks: &[Check], name: &str) -> Status {
        checks
            .iter()
            .find(|check| check.name == name)
            .map(|check| check.status)
            .unwrap_or_else(|| panic!("no {name} check"))
    }

    fn run_output(temp: &tempfile::TempDir, argv: &[&str], probes: &Probes) -> (i32, String) {
        current_skills(&global(temp));
        let mut out = Vec::new();
        let mut err = Vec::new();
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let code = {
            let mut ctx = Ctx {
                cwd: temp.path().to_path_buf(),
                global: global(temp),
                out: &mut out,
                err: &mut err,
            };
            run_with(&mut ctx, &argv, probes).expect("doctor runs")
        };
        (code, String::from_utf8_lossy(&out).into_owned())
    }

    #[test]
    fn every_check_passes_on_a_healthy_machine() {
        let temp = tempfile::tempdir().expect("tempdir");
        current_skills(&global(&temp));
        let checks = super::checks(temp.path(), &global(&temp), false, &probes());
        let failed: Vec<_> = checks
            .iter()
            .filter(|check| check.status != Status::Ok)
            .map(|check| format!("{}: {} {}", check.name, check.status.as_str(), check.detail))
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
        assert_eq!(checks.len(), 7);
        assert_eq!(
            checks[4].detail,
            "Distill picks it: [subagents.models] x100-judge, else code-reviewer, else this chat's model (a self-review)"
        );
    }

    #[test]
    fn git_missing_fails_and_says_so() {
        let temp = tempfile::tempdir().expect("tempdir");
        let probes = Probes {
            git: no_git,
            ..probes()
        };
        let checks = super::checks(temp.path(), &global(&temp), false, &probes);
        assert_eq!(status(&checks, "git"), Status::Fail);
        assert_eq!(checks[0].detail, "git was not found on PATH");
    }

    #[test]
    fn an_unwritable_global_folder_fails() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("home");
        fs::write(&file, "not a folder\n").expect("file");
        let checks = super::checks(temp.path(), &file, false, &probes());
        assert_eq!(status(&checks, "home"), Status::Fail);
        assert!(
            checks[1].detail.contains("is not writable"),
            "{}",
            checks[1].detail
        );
    }

    #[test]
    fn missing_or_stale_skills_warn_with_the_session_hint() {
        let temp = tempfile::tempdir().expect("tempdir");
        let checks = super::checks(temp.path(), &global(&temp), false, &probes());
        let skills = &checks[2];
        assert_eq!(skills.status, Status::Warn);
        assert_eq!(
            skills.fix.as_deref(),
            Some("Distill extracts them when a session starts.")
        );

        current_skills(&global(&temp));
        std::fs::write(global(&temp).join("skills/.distill-x100-version"), "old").expect("version");
        let checks = super::checks(temp.path(), &global(&temp), false, &probes());
        assert_eq!(status(&checks, "skills"), Status::Warn);
    }

    #[test]
    fn settings_fail_on_errors_and_warn_on_unknown_settings() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = global(&temp);
        fs::create_dir_all(&global).expect("home");
        fs::write(global.join("config.json"), "{not json").expect("config");
        let checks = super::checks(temp.path(), &global, false, &probes());
        assert_eq!(status(&checks, "settings"), Status::Fail);

        fs::write(global.join("config.json"), r#"{"nonsense":true}"#).expect("config");
        let rows = super::checks(temp.path(), &global, false, &probes());
        assert_eq!(status(&rows, "settings"), Status::Warn);
        assert!(rows[3].detail.contains("nonsense"), "{}", rows[3].detail);

        fs::write(
            global.join("config.json"),
            r#"{"review":{"enabled":"yes"}}"#,
        )
        .expect("config");
        let rows = super::checks(temp.path(), &global, false, &probes());
        assert_eq!(status(&rows, "settings"), Status::Fail);
        assert!(
            rows[3].detail.contains("review.enabled"),
            "{}",
            rows[3].detail
        );
    }

    #[test]
    fn judge_off_warns_and_a_set_judge_is_ok() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = global(&temp);
        fs::create_dir_all(&global).expect("home");
        fs::write(
            global.join("config.json"),
            r#"{"review":{"enabled":false}}"#,
        )
        .expect("config");
        let checks = super::checks(temp.path(), &global, false, &probes());
        let judge = checks
            .iter()
            .find(|check| check.name == "judge")
            .expect("judge");
        assert_eq!(judge.status, Status::Warn);
        assert_eq!(judge.detail, "the judge is off");

        fs::write(global.join("config.json"), r#"{"review":{"model":"muse"}}"#).expect("config");
        let rows = super::checks(temp.path(), &global, false, &probes());
        assert_eq!(status(&rows, "judge"), Status::Ok);

        fs::write(
            global.join("config.json"),
            r#"{"review":{"command":"judge --print"}}"#,
        )
        .expect("config");
        let rows = super::checks(temp.path(), &global, false, &probes());
        assert_eq!(status(&rows, "judge"), Status::Ok);
    }

    #[test]
    fn a_missing_browser_warns_and_names_what_was_looked_for() {
        let temp = tempfile::tempdir().expect("tempdir");
        let probes = Probes {
            browser: no_browser,
            ..probes()
        };
        let checks = super::checks(temp.path(), &global(&temp), false, &probes);
        let browser = checks
            .iter()
            .find(|check| check.name == "browser")
            .expect("browser");
        assert_eq!(browser.status, Status::Warn);
        assert!(
            browser.detail.contains("X100_BROWSER"),
            "{}",
            browser.detail
        );
        assert!(
            browser.detail.contains("Microsoft Edge"),
            "{}",
            browser.detail
        );
    }

    #[test]
    fn deep_checks_validate_and_launch() {
        assert_eq!(validate_check(Vec::new()).status, Status::Ok);
        let failed = validate_check(vec!["100x: no SKILL.md".to_owned()]);
        assert_eq!(failed.status, Status::Fail);
        assert!(failed.detail.contains("100x: no SKILL.md"));

        assert_eq!(
            launch_check(Some(PathBuf::from("/opt/chrome")), &probes()).status,
            Status::Ok
        );
        let failing = Probes {
            launch: launch_fail,
            ..probes()
        };
        let failed = launch_check(Some(PathBuf::from("/opt/chrome")), &failing);
        assert_eq!(failed.status, Status::Warn);
        assert_eq!(failed.detail, "the browser exited at once");

        let temp = tempfile::tempdir().expect("tempdir");
        let checks = super::checks(temp.path(), &global(&temp), true, &probes());
        assert_eq!(checks.len(), 9);
        assert_eq!(status(&checks, "validate"), Status::Ok);
        assert_eq!(status(&checks, "browser launch"), Status::Ok);
    }

    #[test]
    fn a_damaged_signing_key_fails_with_the_way_out() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = global(&temp);
        fs::create_dir_all(&global).expect("home");
        let file = global.join("audit.key");
        fs::write(&file, "abc\n").expect("key");
        let checks = super::checks(temp.path(), &global, false, &probes());
        let key = checks
            .iter()
            .find(|check| check.name == "signing key")
            .expect("key");
        assert_eq!(key.status, Status::Fail);
        assert_eq!(
            key.detail,
            format!(
                "the signing key in {} is damaged: move it aside and 100x makes a new one",
                file.display()
            )
        );

        fs::write(&file, format!("{}\n", "ab".repeat(32))).expect("key");
        let checks = super::checks(temp.path(), &global, false, &probes());
        assert_eq!(status(&checks, "signing key"), Status::Ok);
    }

    #[test]
    fn json_keeps_every_check_quiet_hides_ok_rows_and_a_fail_exits_one() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, out) = run_output(&temp, &["--json"], &probes());
        assert_eq!(code, 0);
        let rows: Vec<Value> = serde_json::from_str(&out).expect("json");
        assert_eq!(rows.len(), 7);
        assert_eq!(rows[0]["name"], "git");

        let (code, out) = run_output(&temp, &["--quiet"], &probes());
        assert_eq!(code, 0);
        assert!(!out.contains("ok "), "{out}");
        assert!(out.contains("0 fail, 0 warn, 7 ok."), "{out}");

        let probes = Probes {
            git: no_git,
            ..probes()
        };
        let (code, out) = run_output(&temp, &[], &probes);
        assert_eq!(code, 1);
        assert!(out.contains("fail git"), "{out}");
        assert!(out.contains("1 fail, 0 warn, 6 ok."), "{out}");
    }

    #[test]
    fn a_judge_warning_prints_first_and_formatting_matches_upstream() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = global(&temp);
        fs::create_dir_all(&global).expect("home");
        fs::write(
            global.join("config.json"),
            r#"{"review":{"enabled":false}}"#,
        )
        .expect("config");
        current_skills(&global);
        let mut out = Vec::new();
        let mut err = Vec::new();
        {
            let mut ctx = Ctx {
                cwd: temp.path().to_path_buf(),
                global: global.clone(),
                out: &mut out,
                err: &mut err,
            };
            run_with(&mut ctx, &[], &probes()).expect("doctor runs");
        }
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("Read this first\nwarn judge"), "{text}");
        let line =
            format_check(&Check::new("browser", Status::Warn, "missing").with_fix("Install one."));
        assert_eq!(
            line,
            "warn browser                    missing\n                               fix: Install one."
        );
    }

    #[test]
    fn a_check_is_one_line_with_the_status_word_padded() {
        let line = format_check(&Check::new("git", Status::Ok, "git version 2.50.0"));
        assert_eq!(line, "ok   git                        git version 2.50.0");
    }
}
