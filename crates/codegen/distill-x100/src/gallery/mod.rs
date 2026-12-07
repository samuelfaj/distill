// Modified for Distill by Samuel Fajreldines, 2026.
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::Value;

use crate::project::{read_run, state_file};
use crate::runlog::in_progress::{in_progress, in_progress_lines};
use crate::runlog::runfile::{list_problems, modern};
use crate::{CmdResult, Ctx, Fail, args, config, proc, words};

pub mod closing_line;
pub mod look_first;
pub mod page;
pub mod registry;
pub mod run_dir;
pub mod score;
pub mod server;
pub mod why_not;

/// Rebuilds the report of each run whose files are still in the run's own folder.
/// A run whose files moved aside keeps its page: the facts there belong to the other run.
pub fn refresh_reports(entries: &[Value], refresh: fn(&Path, &Path) -> Result<(), Fail>) {
    for entry in entries {
        let Some(root) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        let root = Path::new(root);
        let state = state_file(root, &[]);
        if run_dir::run_dir(entry) != state {
            continue;
        }
        let Ok(run) = read_run(root) else {
            continue;
        };
        if run.is_null() || !list_problems(&run).is_empty() {
            continue;
        }
        let _ = refresh(root, &state);
    }
}

fn morning_dir(global: &Path) -> PathBuf {
    global.join("morning")
}

fn gallery_file(global: &Path) -> PathBuf {
    morning_dir(global).join("index.html")
}

pub const MORNING_USAGE: &str = "
100x morning [--since 18h|2d] [--all] [--open] [--json]
100x morning --serve [--detach] [--port N] [--since 18h] [--all] [--open]
100x morning --stop

Collects every finished run from the registry, best verdict first, prints a ranking you can read out (four lines for each of the best five, one line for the rest), and writes
~/.distill/x100/morning/index.html, where each button copies a run command. Default window is morning.windowHours from the config.
--serve starts a local server (127.0.0.1 only, random token in the URL) where Run and Stop start each prototype's
dev server for you. --detach keeps it running in the background. --stop ends it and the prototypes it started.
Under the ranking, \"In progress\" lists the runs that began (at their first 100x log) and have not finished: where each stands and the line that picks it up.
A run nobody touched inside the window is counted, and --all lists it. --json prints the finished runs only.
";

/// The best few get four lines each. Past that, one line each.
const DETAILED: usize = 5;

fn js_number(value: Option<&Value>) -> String {
    match value.and_then(Value::as_f64) {
        Some(number) if number.fract() == 0.0 => format!("{}", number as i64),
        Some(number) => number.to_string(),
        None => "undefined".to_owned(),
    }
}

fn ranking(entries: &[Value], label: &str, all: bool, building: usize) -> String {
    let entries: Vec<Value> = entries.iter().map(modern).collect();
    if entries.is_empty() {
        return format!("Report. {}", page::empty_line(label, all, building));
    }
    let why = look_first::held_back(&entries);
    let mut lines = vec![format!("Report. {}", page::lede(&entries, label))];
    if !why.is_empty() {
        lines.push(why);
    }
    for (index, entry) in entries.iter().enumerate() {
        let mode = entry.get("mode").and_then(Value::as_str).unwrap_or("");
        let title = entry.get("title").and_then(Value::as_str).unwrap_or("");
        let title = if mode == "mockup" || mode == "solo" {
            format!("{title} ({mode})")
        } else {
            title.to_owned()
        };
        let word = look_first::decision(entry).unwrap_or_default();
        let rank = format!("{:02}", index + 1);
        let what = words::say_what(entry.get("pitch").and_then(Value::as_str).unwrap_or(""));
        let moment = entry.get("moment").and_then(Value::as_str).unwrap_or("");
        if index >= DETAILED {
            if index == DETAILED {
                lines.push(String::new());
                lines.push("The rest, one line each. The gallery has the detail.".to_owned());
            }
            lines.push(format!(
                "{rank} {word:<4} {title}. {what}{}",
                if moment.encode_utf16().count() <= 90 {
                    format!(" Moment: {moment}")
                } else {
                    String::new()
                }
            ));
            let shown = why_not::shown_reasons(&why_not::reasons_for(entry), 1);
            if let Some(first) = shown.first.first() {
                lines.push(format!(
                    "   why    {}{}",
                    why_not::reason_text(first, Some(why_not::SHORT)),
                    if shown.more > 0 {
                        format!("; and {} more on its card", shown.more)
                    } else {
                        String::new()
                    }
                ));
            }
            continue;
        }
        let shown = why_not::shown_reasons(&why_not::reasons_for(entry), why_not::SHOWN);
        let mut reasons: Vec<String> = shown
            .first
            .iter()
            .map(|reason| why_not::reason_text(reason, Some(why_not::SHORT)))
            .collect();
        if shown.more > 0 {
            reasons.push(format!("and {} more on its card", shown.more));
        }
        lines.push(format!("{rank} {word:<4} {title}. {what}"));
        if look_first::decision(entry).as_deref() == Some("look") {
            lines.push(format!(
                "   look   builder said {}. {}",
                words::verdict_say(entry.get("verdict").and_then(Value::as_str).unwrap_or("")),
                look_first::trust_line(entry).text
            ));
        }
        for (at, reason) in reasons.iter().enumerate() {
            lines.push(format!(
                "{}{}{reason}",
                if at == 0 { "   why    " } else { "          " },
                if at < shown.first.len() {
                    format!("{}) ", at + 1)
                } else {
                    String::new()
                }
            ));
        }
        lines.push(format!("   moment {moment}"));
        lines.push(format!(
            "   run    cd {} && {}{}",
            page::shell_word(entry.get("path").and_then(Value::as_str).unwrap_or("")),
            entry.get("runCmd").and_then(Value::as_str).unwrap_or(""),
            entry
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .map(|url| format!("  ({url})"))
                .unwrap_or_default()
        ));
        let review = entry.get("review").cloned().unwrap_or(Value::Null);
        let reviewed = match review.get("status").and_then(Value::as_str) {
            Some("reviewed") => format!(
                "review {}{} {} flagged {} fixed",
                review
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined"),
                if review.get("solo").and_then(Value::as_bool) == Some(true) {
                    " (solo, its own judge)"
                } else {
                    ""
                },
                review.get("flags").and_then(Value::as_i64).unwrap_or(0),
                review.get("fixed").and_then(Value::as_i64).unwrap_or(0)
            ),
            _ if mode == "mockup" => "a mockup, no judge by design".to_owned(),
            _ => "UNREVIEWED".to_owned(),
        };
        let matrix = entry.get("matrix").filter(|matrix| !matrix.is_null());
        let sizes = match matrix {
            Some(matrix) => format!(
                "screen sizes {} broken {} weak",
                js_number(matrix.pointer("/totals/broken")),
                js_number(matrix.pointer("/totals/weak"))
            ),
            None => "screen sizes not run".to_owned(),
        };
        lines.push(format!(
            "   checks {}. {reviewed}. {sizes}",
            crate::project::must_not_break::must_not_break_line(Some(entry))
        ));
    }
    lines.join("\n")
}

pub fn run_morning(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    morning(ctx, argv, crate::finish::refresh_report)
}

fn morning(
    ctx: &mut Ctx<'_>,
    argv: &[String],
    refresh: fn(&Path, &Path) -> Result<(), Fail>,
) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[
            ("since", true),
            ("all", false),
            ("open", false),
            ("json", false),
            ("serve", false),
            ("detach", false),
            ("stop", false),
            ("port", true),
        ],
        false,
    )?;
    if parsed.flag("stop") {
        let info = server::read_info(&ctx.global);
        let Some(info) = info else {
            let stale = server::info_file(&ctx.global).exists();
            let _ = fs::remove_file(server::info_file(&ctx.global));
            ctx.say(if stale {
                "no gallery server is running. Removed a stale server.json, and no process was signaled"
            } else {
                "no gallery server is running"
            });
            return Ok(0);
        };
        let pid = info.get("pid").and_then(Value::as_u64).unwrap_or(0);
        server::stop_server(&ctx.global, &info)?;
        ctx.say(format!("stopped the gallery server (pid {pid})"));
        return Ok(0);
    }
    let hours = match parsed.value("since") {
        Some(text) => registry::parse_window(text),
        None => config::load(&ctx.cwd, &ctx.global)?
            .effective
            .pointer("/morning/windowHours")
            .and_then(Value::as_f64),
    };
    if hours.is_none_or(|hours| hours == 0.0) {
        return Err(Fail::new(
            "--since takes hours or days, for example 18h or 2d.",
        ));
    }
    let label = page::window_words(hours, parsed.flag("all"));
    if parsed.flag("serve") {
        return serve(ctx, &parsed, hours, refresh);
    }
    let now = Utc::now().timestamp_millis();
    let entries = registry::select(&ctx.global, hours, parsed.flag("all"), now);
    if parsed.flag("json") {
        let text = serde_json::to_string_pretty(&Value::Array(entries))
            .map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
        return Ok(0);
    }
    refresh_reports(&entries, refresh);
    fs::create_dir_all(morning_dir(&ctx.global))?;
    let file = gallery_file(&ctx.global);
    let older = if entries.is_empty() && !parsed.flag("all") {
        registry::select(&ctx.global, None, true, now)
    } else {
        Vec::new()
    };
    let nothing_older = parsed.flag("all") || (entries.is_empty() && older.is_empty());
    let mut older_href = None;
    if !older.is_empty() {
        refresh_reports(&older, refresh);
        older_href = Some("index-all.html");
        let unfinished = in_progress(&ctx.global, None, true, now);
        let html = page::render_gallery(
            &older,
            &page::GalleryOptions {
                mode: "static",
                generated_at: Utc::now(),
                window_label: "so far",
                all: true,
                older_href: None,
                left_out: registry::count_left_out(&ctx.global, None, true, now),
                in_progress: Some(&unfinished),
            },
        );
        fs::write(morning_dir(&ctx.global).join("index-all.html"), html)?;
    }
    let unfinished = in_progress(&ctx.global, hours, parsed.flag("all"), now);
    let html = page::render_gallery(
        &entries,
        &page::GalleryOptions {
            mode: "static",
            generated_at: Utc::now(),
            window_label: &label,
            all: nothing_older,
            older_href,
            left_out: registry::count_left_out(&ctx.global, hours, parsed.flag("all"), now),
            in_progress: Some(&unfinished),
        },
    );
    fs::write(&file, html)?;
    let mut out = vec![ranking(
        &entries,
        &label,
        nothing_older,
        unfinished.runs.len(),
    )];
    out.extend(in_progress_lines(&unfinished));
    ctx.say(out.join("\n"));
    ctx.say(format!("\ngallery {}", file.display()));
    if entries.iter().any(|entry| {
        entry
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| !url.is_empty())
    }) {
        ctx.say(page::COPY_ONLY.replace('`', ""));
    }
    if parsed.flag("open") {
        proc::open_target(&file.to_string_lossy());
    }
    Ok(0)
}

#[allow(
    clippy::disallowed_methods,
    reason = "the detached gallery server runs in the background after this command exits"
)]
fn serve(
    ctx: &mut Ctx<'_>,
    parsed: &args::Parsed,
    hours: Option<f64>,
    refresh: fn(&Path, &Path) -> Result<(), Fail>,
) -> CmdResult {
    if let Some(existing) = server::read_info(&ctx.global) {
        if let Some(old) = server::staleness(&existing) {
            let running = old.get("running").and_then(Value::as_u64).unwrap_or(0);
            if running > 0 {
                return Err(Fail::new(format!(
                    "The gallery that is running was started by an older 100x, so it still shows the old page, and it has {} running that a restart would stop. To get the new page, run `100x morning --stop` and then `100x morning --serve` again. To go on with the old one: {}",
                    words::plural(running as usize, "prototype"),
                    existing.get("url").and_then(Value::as_str).unwrap_or("")
                )));
            }
            server::stop_server(&ctx.global, &existing)?;
            ctx.say("The gallery that was running was started by an older 100x, so it was restarted to show the new page.");
        } else {
            ctx.say(format!(
                "gallery server already running\n{}",
                existing.get("url").and_then(Value::as_str).unwrap_or("")
            ));
            if parsed.flag("open")
                && let Some(url) = existing.get("url").and_then(Value::as_str)
            {
                proc::open_target(url);
            }
            return Ok(0);
        }
    }
    if parsed.flag("detach") {
        fs::create_dir_all(morning_dir(&ctx.global))?;
        let log = morning_dir(&ctx.global).join("server.log");
        let handle = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)?;
        let mut command_args: Vec<String> = vec!["morning".to_owned(), "--serve".to_owned()];
        if let Some(since) = parsed.value("since") {
            command_args.push("--since".to_owned());
            command_args.push(since.to_owned());
        }
        if parsed.flag("all") {
            command_args.push("--all".to_owned());
        }
        if let Some(port) = parsed.value("port") {
            command_args.push("--port".to_owned());
            command_args.push(port.to_owned());
        }
        let self_command = crate::cli::self_command();
        let mut command = std::process::Command::new(&self_command[0]);
        command.args(&self_command[1..]);
        command.args(&command_args);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(handle.try_clone()?))
            .stderr(std::process::Stdio::from(handle));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command.spawn()?;
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(150));
            if let Some(started) = server::read_info(&ctx.global) {
                let url = started.get("url").and_then(Value::as_str).unwrap_or("");
                ctx.say(format!(
                    "gallery server running\n{url}\nStop it with: 100x morning --stop"
                ));
                if parsed.flag("open") {
                    proc::open_target(url);
                }
                return Ok(0);
            }
        }
        return Err(Fail::new(format!(
            "The gallery server did not start. See {}",
            log.display()
        )));
    }
    let port = parsed
        .value("port")
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(0);
    let mut server = server::start_server(&ctx.global, port, hours, parsed.flag("all"), refresh)?;
    fs::create_dir_all(morning_dir(&ctx.global))?;
    let record = server::info_record(server.port, &server.url);
    fs::write(
        server::info_file(&ctx.global),
        serde_json::to_string(&record).map_err(|error| Fail::new(error.to_string()))?,
    )?;
    ctx.say(format!("gallery server running\n{}", server.url));
    if parsed.flag("open") {
        proc::open_target(&server.url);
    }
    server::wait_for_shutdown(&ctx.global, &mut server);
    Ok(0)
}

pub const REGISTRY_USAGE: &str = "
100x registry list [--since 18h|2d] [--all] [--json]
100x registry remove <id>      (the id is the last column of list)
100x registry path

The registry is ~/.distill/x100/runs.jsonl, one line per finished run. 100x finish adds to it.
";

pub fn run_registry(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let (sub, rest) = argv
        .split_first()
        .map(|(sub, rest)| (sub.as_str(), rest))
        .unwrap_or(("list", &[]));
    let parsed = args::parse(
        rest,
        &[("since", true), ("all", false), ("json", false)],
        true,
    )?;
    if sub == "path" {
        ctx.say(registry::registry_file(&ctx.global).display().to_string());
    } else if sub == "remove" {
        let Some(id) = parsed.positionals.first() else {
            return Err(Fail::new("Usage: 100x registry remove <id>"));
        };
        let removed = registry::remove(&ctx.global, id)?;
        ctx.say(if removed > 0 {
            format!("removed {}", words::plural(removed, "run"))
        } else {
            "no run has that id. `100x registry list` shows the finished ones, and the id is the last column. `100x morning` gives the id of one that is not finished.".to_owned()
        });
    } else if sub == "list" {
        let since = parsed.value("since");
        let hours = since.and_then(registry::parse_window);
        if since.is_some() && hours.is_none() {
            return Err(Fail::new(
                "--since takes hours or days, for example 18h or 2d.",
            ));
        }
        let entries = registry::select(
            &ctx.global,
            hours,
            parsed.flag("all") || hours.is_none(),
            Utc::now().timestamp_millis(),
        );
        if parsed.flag("json") {
            let text = serde_json::to_string_pretty(&Value::Array(entries))
                .map_err(|error| Fail::new(error.to_string()))?;
            ctx.say(text);
        } else if entries.is_empty() {
            ctx.say("no finished runs");
        } else {
            for entry in entries {
                let mode = entry.get("mode").and_then(Value::as_str).unwrap_or("");
                let title = entry.get("title").and_then(Value::as_str).unwrap_or("");
                let title = if mode == "mockup" || mode == "solo" {
                    format!("{title} ({mode})")
                } else {
                    title.to_owned()
                };
                ctx.say(format!(
                    "{:<16} {:<4} {}  {}  {}",
                    words::when(
                        entry
                            .get("finishedAt")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    ),
                    look_first::decision(&entry).unwrap_or_default(),
                    title,
                    entry.get("path").and_then(Value::as_str).unwrap_or(""),
                    entry.get("id").and_then(Value::as_str).unwrap_or("")
                ));
            }
        }
    } else {
        return Err(Fail::new(format!("unknown registry command \"{sub}\".")));
    }
    Ok(0)
}

/// A short name for the code on disk now. A server keeps the code it started with,
/// so a server whose stamp differs is serving an old page.
pub fn build_stamp() -> String {
    format!(
        "distill-x100 {} {}",
        crate::embedded::UPSTREAM_VERSION,
        &crate::embedded::UPSTREAM_COMMIT[..12]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranked_entries(moment: &str) -> Vec<Value> {
        (0..=DETAILED)
            .map(|at| {
                serde_json::json!({
                    "title": format!("Run {at}"),
                    "pitch": "It works.",
                    "moment": if at == DETAILED { moment.to_owned() } else { "A moment.".to_owned() },
                    "verdict": "fine",
                    "finishedAt": "2026-11-15T00:00:00.000Z"
                })
            })
            .collect()
    }

    #[test]
    fn a_moment_of_ninety_utf16_units_is_shown_and_more_is_not() {
        let ascii = "a".repeat(90);
        assert!(ranking(&ranked_entries(&ascii), "18h", false, 0).contains("Moment: "));
        // 46 chars, but 92 UTF-16 units: upstream's `moment.length <= 90` omits it.
        let emoji = "🙂".repeat(46);
        assert!(emoji.chars().count() <= 90);
        assert!(!ranking(&ranked_entries(&emoji), "18h", false, 0).contains("Moment: "));
    }

    #[test]
    fn a_since_window_of_zero_is_rejected_like_upstream() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ctx = Ctx {
            cwd: temp.path().to_path_buf(),
            global: temp.path().join("x100"),
            out: &mut out,
            err: &mut err,
        };
        let fail = run_morning(&mut ctx, &["--since".to_owned(), "0".to_owned()])
            .expect_err("--since 0 must fail");
        assert!(fail.message.contains("--since takes hours or days"));
    }
}
