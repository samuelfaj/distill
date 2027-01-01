// Modified for Distill by Samuel Fajreldines, 2026.
//! The `100x` command: the dispatcher, `help`, and the commands that are
//! small or that Distill replaces.

use std::net::TcpListener;

use crate::{CmdResult, Ctx, Fail, args, embedded};

type Handler = fn(&mut Ctx<'_>, &[String]) -> CmdResult;

pub struct Command {
    pub name: &'static str,
    pub summary: &'static str,
    pub usage: &'static str,
    pub run: Handler,
    /// Takes the flags of the tool it runs, so `--help` is passed on.
    pub pass_through: bool,
    /// The help page for the words after the command's name, for a command
    /// with pages of its own (`100x eval bakeoff score --help`).
    pub help: Option<fn(&[String]) -> String>,
}

const fn command(
    name: &'static str,
    summary: &'static str,
    usage: &'static str,
    run: Handler,
) -> Command {
    Command {
        name,
        summary,
        usage,
        run,
        pass_through: false,
        help: None,
    }
}

pub const COMMANDS: &[Command] = &[
    command(
        "init",
        "Set up the .100x folder in a project and detect its stack.",
        crate::state::INIT_USAGE,
        crate::state::run_init,
    ),
    command(
        "install",
        "Link the skills, bootstrap ~/.100x and put 100x on PATH (or undo it).",
        INSTALL_USAGE,
        run_install,
    ),
    command(
        "config",
        "Show or change settings (defaults, global, project).",
        crate::config::USAGE,
        crate::config::run,
    ),
    command(
        "clock",
        "Keep a deadline and say how much time is left.",
        crate::runlog::clock::USAGE,
        crate::runlog::clock::run,
    ),
    command(
        "log",
        "Append a row to the decisions log, or show the last rows.",
        crate::runlog::decisions::USAGE,
        crate::runlog::decisions::run,
    ),
    command(
        "status",
        "Show where this run stands, and whether it is finished.",
        crate::state::STATUS_USAGE,
        crate::state::run_status,
    ),
    command(
        "run",
        "Read and write the run facts in .100x/run.json without hand editing JSON.",
        crate::runlog::runfile::USAGE,
        crate::runlog::runfile::run,
    ),
    command(
        "shots",
        "Screenshot and check a page across many resolutions and states.",
        crate::shots::USAGE,
        crate::shots::run,
    ),
    command(
        "port",
        "Print a free local port for a dev server.",
        PORT_USAGE,
        run_port,
    ),
    command(
        "prompt",
        "Check the prompt in project.md, or print it to paste into another chat.",
        crate::project::prompt::USAGE,
        crate::project::prompt::run,
    ),
    command(
        "ref",
        "Print a shared reference of the 100x suite by name.",
        REF_USAGE,
        run_ref,
    ),
    command(
        "verify",
        "Keep the verified properties of the code in a ledger in the project, and say which rule covers a piece of code.",
        crate::verify::USAGE,
        crate::verify::run,
    ),
    command(
        "brief",
        "Write the reviewer brief for this project.",
        crate::review::BRIEF_USAGE,
        crate::review::run_brief,
    ),
    command(
        "review-call",
        "Say how to start the configured judge.",
        crate::review::REVIEW_CALL_USAGE,
        crate::review::run_review_call,
    ),
    command(
        "review-run",
        "Start, check or stop the judge as a shell command.",
        crate::review::REVIEW_RUN_USAGE,
        crate::review::run_review_run,
    ),
    command(
        "review-verify",
        "Check which model the app ran for a helper, from its own log.",
        crate::review::REVIEW_VERIFY_USAGE,
        crate::review::run_review_verify,
    ),
    command(
        "helper",
        "Start a helper on a Cursor model through the Cursor SDK.",
        HELPER_USAGE,
        run_helper,
    ),
    command(
        "solo",
        "Check and start the challenge files of a solo run.",
        crate::solo::USAGE,
        crate::solo::run,
    ),
    command(
        "triage",
        "Check that every reviewer finding has a decision and a reason.",
        crate::review::TRIAGE_USAGE,
        crate::review::run_triage,
    ),
    command(
        "report",
        "Rebuild this run's own REPORT.md and REPORT.html. The page with every run is made by morning.",
        crate::finish::REPORT_USAGE,
        crate::finish::run_report,
    ),
    command(
        "finish",
        "Validate and close a run, write the report, register it for the report page.",
        crate::finish::FINISH_USAGE,
        crate::finish::run_finish,
    ),
    command(
        "registry",
        "List or prune the finished runs behind the report page.",
        crate::gallery::REGISTRY_USAGE,
        crate::gallery::run_registry,
    ),
    command(
        "morning",
        "The report page with every finished run, the one the owner opens by saying report. It copies each run command, or starts the run with --serve.",
        crate::gallery::MORNING_USAGE,
        crate::gallery::run_morning,
    ),
    command(
        "night",
        "Plan, feed and read a night of several briefs.",
        crate::night::USAGE,
        crate::night::run,
    ),
    command(
        "watchdog",
        "Keep an unattended run alive with a scheduled message.",
        crate::night::WATCHDOG_USAGE,
        crate::night::run_watchdog,
    ),
    command(
        "upstream",
        "List pstack commits newer than the one 100x was built from.",
        UPSTREAM_USAGE,
        run_upstream,
    ),
    command(
        "browsers",
        "Install Playwright and Chromium into ~/.100x if they are missing.",
        crate::shots::BROWSERS_USAGE,
        crate::shots::run_browsers,
    ),
    Command {
        name: "text",
        summary: "Lint and check copy with unslop-text.",
        usage: crate::text::USAGE,
        run: crate::text::run,
        pass_through: true,
        help: None,
    },
    Command {
        name: "eval",
        summary: "Routing and bake-off evals for the skills.",
        usage: crate::eval::USAGE,
        run: crate::eval::run,
        pass_through: false,
        help: Some(crate::eval::help::eval_help),
    },
    command(
        "validate",
        "Check the skill files for structure, links and prose rules.",
        crate::validate::USAGE,
        crate::validate::run,
    ),
    command(
        "doctor",
        "Check that the install and its tools are healthy.",
        crate::doctor::USAGE,
        crate::doctor::run,
    ),
];

const HELP_GROUPS: &[(&str, &[&str])] = &[
    (
        "During a run",
        &[
            "init", "prompt", "status", "log", "run", "clock", "port", "shots", "text", "ref",
            "verify", "report", "finish",
        ],
    ),
    (
        "Judging",
        &[
            "brief",
            "review-call",
            "review-run",
            "review-verify",
            "helper",
            "solo",
            "triage",
            "eval",
        ],
    ),
    (
        "Nights and mornings",
        &["night", "watchdog", "morning", "registry"],
    ),
    (
        "Setup and health",
        &[
            "install", "config", "browsers", "doctor", "validate", "upstream",
        ],
    ),
];

fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

fn help(ctx: &mut Ctx<'_>, topic: Option<&str>, words: &[String]) -> CmdResult {
    // An empty name is no name, as upstream's `if (topic)` treats it.
    if let Some(topic) = topic.filter(|topic| !topic.is_empty()) {
        let command = find(topic)
            .ok_or_else(|| Fail::new(format!("unknown command \"{topic}\". Run `100x help`.")))?;
        let page = match command.help {
            Some(page) => {
                let words: Vec<String> = words
                    .iter()
                    .filter(|word| !word.starts_with('-'))
                    .cloned()
                    .collect();
                page(&words)
            }
            None => command.usage.trim().to_owned(),
        };
        ctx.say(format!(
            "100x {}\n\n{}\n\n{}",
            command.name, command.summary, page
        ));
        return Ok(0);
    }
    let width = COMMANDS
        .iter()
        .map(|command| command.name.len())
        .max()
        .unwrap_or(0);
    ctx.say("100x. One-thread prototype pipeline.\n\nUsage: 100x <command> [options]");
    for (heading, names) in HELP_GROUPS {
        ctx.say(format!("\n{heading}"));
        for name in *names {
            if let Some(command) = find(name) {
                ctx.say(format!("  {:width$}  {}", command.name, command.summary));
            }
        }
    }
    ctx.say("\nRun `100x <command> --help` for flags.");
    Ok(0)
}

/// Runs one `100x` command line and returns the exit code. A failure prints
/// its message to stderr.
pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> i32 {
    let result = dispatch(ctx, argv);
    match result {
        Ok(code) => code,
        Err(fail) => {
            ctx.warn(&fail.message);
            fail.code
        }
    }
}

fn dispatch(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let Some((name, rest)) = argv.split_first() else {
        return help(ctx, None, &[]);
    };
    if name.is_empty() {
        return help(
            ctx,
            rest.first().map(String::as_str),
            rest.get(1..).unwrap_or_default(),
        );
    }
    match name.as_str() {
        "help" | "--help" | "-h" => {
            return help(
                ctx,
                rest.first().map(String::as_str),
                rest.get(1..).unwrap_or_default(),
            );
        }
        "version" | "--version" | "-v" => {
            ctx.say(format!(
                "100x {} (built into Distill, upstream commit {})",
                embedded::UPSTREAM_VERSION,
                &embedded::UPSTREAM_COMMIT[..8]
            ));
            return Ok(0);
        }
        _ => {}
    }
    let command = find(name)
        .ok_or_else(|| Fail::new(format!("unknown command \"{name}\". Run `100x help`.")))?;
    if !command.pass_through && rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        return help(ctx, Some(name), rest);
    }
    (command.run)(ctx, rest)
}

static SELF_COMMAND: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Sets the command line that runs `100x` again, such as `["/path/distill", "x100"]`.
/// The first call wins.
pub fn set_self_command(command: Vec<String>) {
    let _ = SELF_COMMAND.set(command);
}

/// The command line that runs `100x` again, for a detached server or a
/// message that names the command. Defaults to this executable, with `x100`
/// after it unless the executable is the standalone `x100` binary.
pub fn self_command() -> Vec<String> {
    SELF_COMMAND
        .get_or_init(|| {
            let exe = std::env::current_exe().unwrap_or_else(|_| "distill".into());
            let standalone = exe
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.starts_with("x100"));
            let mut command = vec![exe.to_string_lossy().into_owned()];
            if !standalone {
                command.push("x100".to_owned());
            }
            command
        })
        .clone()
}

/// The process entry point: real stdout, stderr, cwd and global folder.
pub fn main(argv: &[String]) -> i32 {
    crate::signals::install_handlers();
    // Never locked for the whole command: a worker thread that writes to either would wait for a main thread that
    // waits for the worker.
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let mut ctx = Ctx {
        cwd,
        global: crate::paths::global_dir(),
        out: &mut out,
        err: &mut err,
    };
    let code = match dispatch(&mut ctx, argv) {
        Ok(code) => code,
        Err(fail) => {
            ctx.warn(format!("100x: {}", fail.message));
            fail.code
        }
    };
    let _ = ctx.out.flush();
    code
}

const PORT_USAGE: &str = "
100x port [--count N]

Prints a free TCP port on 127.0.0.1, one per line with --count. Start a dev server on it with
`PORT=$(100x port) npm run dev` or the framework's own port flag, so parallel runs and the report page
never fight over 3000 or 5173. The port is free when printed and nothing holds it for you.
";

/// A free TCP port on 127.0.0.1.
pub fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// A radix literal's digits as a number. `Number` reads a leading `+` or `-`
/// as a sign only for decimal text, so `0x+3` and `0x-3` are NaN, not 3 and -3.
fn radix_number(digits: &str, radix: u32) -> Option<f64> {
    if digits.starts_with(['+', '-']) {
        return None;
    }
    Some(u64::from_str_radix(digits, radix).ok()? as f64)
}

/// `Number(text)` as port.mjs reads it, then the whole-number range it checks.
fn parse_count(text: &str) -> Option<usize> {
    let text = text.trim();
    let number = if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        radix_number(digits, 16)?
    } else if let Some(digits) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
        radix_number(digits, 8)?
    } else if let Some(digits) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
        radix_number(digits, 2)?
    } else {
        text.parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())?
    };
    if number.fract() != 0.0 || !(1.0..=50.0).contains(&number) {
        return None;
    }
    Some(number as usize)
}

fn run_port(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(argv, &[("count", true)], false)?;
    let count = match parsed.value("count") {
        None => 1,
        Some(text) => parse_count(text)
            .ok_or_else(|| Fail::new("--count takes a whole number from 1 to 50."))?,
    };
    let mut ports = Vec::new();
    while ports.len() < count {
        let port = free_port()?;
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    ctx.say(
        ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    Ok(0)
}

const REF_USAGE: &str = "
100x ref [<name>]

Prints a shared reference of the 100x suite, such as `100x ref apps`. The files live in the references folder of the 100x skill. The other skills of the suite call
them by name instead of by a path out of their own folder.
With no name it lists every reference and what it is for. A name that is not listed exits with code 1.
";

fn purpose(name: &str) -> String {
    let body = embedded::reference(name).unwrap_or_default();
    let first = body
        .lines()
        .find(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .unwrap_or("")
        .to_owned();
    let sentence = first
        .char_indices()
        .find(|(index, c)| {
            matches!(c, '.' | '!' | '?')
                && first[index + 1..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
        })
        .map_or(first.clone(), |(index, _)| first[..=index].to_owned());
    if sentence.chars().count() > 110 {
        format!("{}...", sentence.chars().take(107).collect::<String>())
    } else {
        sentence
    }
}

fn run_ref(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let names = embedded::references();
    let Some((name, extra)) = argv.split_first().filter(|(name, _)| !name.is_empty()) else {
        let width = names.iter().map(String::len).max().unwrap_or(0);
        for name in &names {
            ctx.say(format!("{name:width$}  {}", purpose(name)));
        }
        return Ok(0);
    };
    if !extra.is_empty() || !names.contains(name) {
        let asked = if extra.is_empty() {
            name.clone()
        } else {
            argv.join(" ")
        };
        return Err(Fail::new(format!(
            "No reference called \"{asked}\". Run `100x ref` for the list: {}.",
            names.join(", ")
        )));
    }
    ctx.print(embedded::reference(name).unwrap_or_default());
    Ok(0)
}

const INSTALL_USAGE: &str = "
100x install [--uninstall] [--force] [--dry-run] [--copy] [--no-unslop] [--no-bin] [--json] [--also claude,codex,opencode,pi,cursor]
             [--also-dir <dir>] [--unslop-text <dir>] [--bin-dir <dir>] [--home <dir>] [--skills-dir <dir>]

Distill builds 100x in: the skills are extracted to ~/.distill/x100/skills and the `100x` command is on the
PATH of every Distill shell. There is nothing to install or to undo.
";

fn run_install(ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    ctx.say("100x is built into Distill: nothing to install. `100x doctor` checks what it needs.");
    Ok(0)
}

const HELPER_USAGE: &str = "
100x helper setup
100x helper login [--force]
100x helper models [--json]
100x helper run --model <id> (--task <text> | --task-file <file>) [--effort <level>] [--context <size>] [--option <id>=<value>]... [--cwd <dir>] [--minutes <n>] [--out <file>] [--receipt <file>] [--stream] [--json]

In Cursor this started helpers through the Cursor SDK. Distill starts every helper, judge and child with its
own `spawn_subagent` tool, so this command only says so.
";

fn run_helper(_ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    Err(Fail::new(
        "100x helper is for Cursor. In Distill, start the helper with the spawn_subagent tool, passing the delegateTask that `100x review-call --json` or `100x night next --json` prints.",
    ))
}

const UPSTREAM_USAGE: &str = "
100x upstream

Prints the upstream release of the 100x Engineer Skill that this Distill build embeds.
";

fn run_upstream(ctx: &mut Ctx<'_>, _argv: &[String]) -> CmdResult {
    ctx.say(format!(
        "100x Engineer Skill {} at commit {}, from https://github.com/DeadInternetStudios/100x-engineer-skill",
        embedded::UPSTREAM_VERSION,
        embedded::UPSTREAM_COMMIT
    ));
    Ok(0)
}

/// Problems in the embedded skills: a missing name or description, or a `100x <word>` that names no command.
pub fn validate_problems() -> Vec<String> {
    let mut problems = Vec::new();
    for (skill, prefix) in embedded::skill_sources() {
        let Some(body) = embedded::text(&format!("{prefix}SKILL.md")) else {
            problems.push(format!("{skill}: no SKILL.md"));
            continue;
        };
        if !body.contains(&format!("\nname: {skill}\n")) {
            problems.push(format!(
                "{skill}: the name in SKILL.md is not the folder name"
            ));
        }
        if !body.contains("\ndescription:") {
            problems.push(format!("{skill}: no description"));
        }
    }
    for (name, bytes) in embedded::FILES {
        if !name.ends_with(".md") || name.starts_with("vendor/") {
            continue;
        }
        let text = String::from_utf8_lossy(bytes);
        for (index, _) in text.match_indices("`100x ") {
            let word: String = text[index + 6..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect();
            if !word.is_empty() && find(&word).is_none() && word != "help" {
                problems.push(format!("{name}: `100x {word}` names no command"));
            }
        }
    }
    problems.sort();
    problems.dedup();
    problems
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Runs a command line in `cwd` with `global` as the global folder and returns (code, stdout, stderr).
    pub fn run_in(
        cwd: &std::path::Path,
        global: &std::path::Path,
        argv: &[&str],
    ) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let code = {
            let mut ctx = Ctx {
                cwd: cwd.to_path_buf(),
                global: global.to_path_buf(),
                out: &mut out,
                err: &mut err,
            };
            run(&mut ctx, &argv)
        };
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    #[test]
    fn help_lists_every_command_once() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, out, _) = run_in(temp.path(), temp.path(), &["help"]);
        assert_eq!(code, 0);
        for command in COMMANDS {
            assert_eq!(
                out.matches(&format!("\n  {} ", command.name)).count(),
                1,
                "{}",
                command.name
            );
        }
        let listed: usize = HELP_GROUPS.iter().map(|(_, names)| names.len()).sum();
        assert_eq!(listed, COMMANDS.len());
    }

    #[test]
    fn an_empty_command_name_prints_help() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, out, err) = run_in(temp.path(), temp.path(), &[""]);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with("100x. One-thread prototype pipeline."));
        let (code, out, err) = run_in(temp.path(), temp.path(), &["help", ""]);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with("100x. One-thread prototype pipeline."));
    }

    #[test]
    fn unknown_command_and_ref() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, _, err) = run_in(temp.path(), temp.path(), &["nope"]);
        assert_eq!(code, 1);
        assert!(err.contains("unknown command \"nope\""));
        let (code, out, _) = run_in(temp.path(), temp.path(), &["ref", "properties"]);
        assert_eq!(code, 0);
        assert!(out.starts_with("# Properties"));
        let (code, _, err) = run_in(temp.path(), temp.path(), &["ref", "nothing"]);
        assert_eq!(code, 1);
        assert!(err.contains("No reference called \"nothing\""));
        // Upstream treats an empty name as no name and lists every reference.
        for argv in [&["ref", ""][..], &["ref", "", "properties"][..]] {
            let (code, out, err) = run_in(temp.path(), temp.path(), argv);
            assert_eq!(code, 0, "{err}");
            assert!(out.contains("properties"), "{out}");
        }
        let (code, out, _) = run_in(temp.path(), temp.path(), &["port", "--count", "3"]);
        assert_eq!(code, 0);
        assert_eq!(out.lines().count(), 3);
    }

    /// `verify mutate` writes its progress from worker threads while the main thread waits for them, so an entry
    /// point that holds the lock of stderr for the whole command never ends.
    #[cfg(unix)]
    #[test]
    fn a_command_ends_when_its_workers_write_to_stderr() {
        if std::env::var_os("X100_MAIN_TEST").is_some() {
            let argv = ["verify", "mutate", "flag", "--max", "1"].map(str::to_owned);
            std::process::exit(main(&argv));
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let root = temp.path().join("project");
        std::fs::create_dir(&root).expect("project");
        std::fs::write(root.join("a.js"), "export const a = true\n").expect("source");
        let (code, _, err) = run_in(
            &root,
            &global,
            &[
                "verify",
                "add",
                "flag",
                "--kind",
                "liveness",
                "--property",
                "The flag is on",
                "--covers",
                "a.js",
                "--command",
                "grep -q true a.js",
                "--level",
                "sampled",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let mut child = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "cli::tests::a_command_ends_when_its_workers_write_to_stderr",
                "--nocapture",
            ])
            .env("X100_MAIN_TEST", "1")
            .env("X100_HOME", &global)
            .current_dir(&root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("child test");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait") {
                break Some(status);
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let status = status.expect("the command never ended");
        assert_eq!(status.code(), Some(0), "the planted defect was not caught");
    }

    #[test]
    fn port_count_reads_a_number_as_javascript_number_does() {
        let temp = tempfile::tempdir().expect("tempdir");
        for (text, wanted) in [
            ("1e1", 10),
            ("3.0", 3),
            ("0x3", 3),
            (" 3 ", 3),
            ("0b11", 3),
            ("0o7", 7),
            ("+3", 3),
            ("3.", 3),
        ] {
            let (code, out, err) = run_in(temp.path(), temp.path(), &["port", "--count", text]);
            assert_eq!(code, 0, "{text}: {err}");
            assert_eq!(out.lines().count(), wanted, "{text}");
        }
        for text in [
            "3.5", "0", "51", "", "1_0", "Infinity", "0x", "0x+3", "0x-3", "0o+7", "0b+1",
        ] {
            let (code, _, err) = run_in(temp.path(), temp.path(), &["port", "--count", text]);
            assert_eq!(code, 1, "{text}: {err}");
            assert!(
                err.contains("--count takes a whole number from 1 to 50."),
                "{text}: {err}"
            );
        }
        let (code, _, err) = run_in(temp.path(), temp.path(), &["port", "--count=-3"]);
        assert_eq!(code, 1, "-3: {err}");
        assert!(err.contains("--count takes a whole number from 1 to 50."));
    }

    #[test]
    fn every_command_a_skill_names_exists() {
        let problems = validate_problems();
        assert!(problems.is_empty(), "{problems:#?}");
    }
}
