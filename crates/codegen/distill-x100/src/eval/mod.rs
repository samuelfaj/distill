// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x eval`: routing and bake-off evals for the skills (upstream
//! `lib/commands/eval.mjs` and `lib/eval/`).

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{Map, Value, json};

use crate::{CmdResult, Ctx, Fail, args};

pub mod blind;
pub mod help;
pub mod pictures;
pub mod plan;
pub mod receipt;
pub mod routing;
pub mod screen;
pub mod stats;
pub mod tally;
pub mod words;

pub use help::USAGE;

use blind::{
    DEFAULT_ARMS, InitOptions, MarkOptions, arm_folder, build_pairs, init_bakeoff, leak_patterns,
    load_config, mark_run, path_words, paths, pinned_mismatch, read_json,
};
use plan::{plan_text, reach_of};
use routing::{
    freeze_run, installed_skills, load_triggers, record_holdout_look, replay_run, routing_report,
    score_routing, stage,
};
use tally::{MIN_DECISIVE, ScoreOptions, bakeoff_report, score_bakeoff};
use words::{duration, plural, shell_path, to_fixed, wrap};

/// The hash of the embedded `evals/PROTOCOL.md`, recorded by `bakeoff init`.
pub fn protocol_hash() -> String {
    let text = crate::embedded::text("evals/PROTOCOL.md").unwrap_or_default();
    receipt::sha256_hex(text.as_bytes())
}

fn absolute(ctx: &Ctx<'_>, target: &str) -> PathBuf {
    let path = Path::new(target);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        ctx.cwd.join(path)
    }
}

fn js_number(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

fn number_text(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

fn number_flag(
    name: &str,
    value: Option<&str>,
    integer: bool,
    positive: bool,
) -> Result<Option<f64>, Fail> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let number = js_number(raw);
    let ok = !raw.trim().is_empty()
        && number.is_finite()
        && if positive {
            number > 0.0
        } else {
            number >= 0.0
        }
        && (!integer || number.fract() == 0.0);
    if !ok {
        return Err(Fail::new(format!(
            "--{name} takes {} {} 0{}. Got \"{raw}\".",
            if integer {
                "a whole number"
            } else {
                "a number"
            },
            if positive { "above" } else { "of" },
            if positive { "" } else { " or more" }
        )));
    }
    Ok(Some(number))
}

fn need_dir(ctx: &Ctx<'_>, target: Option<&String>, action: &str) -> Result<PathBuf, Fail> {
    let Some(target) = target else {
        return Err(Fail::new(format!(
            "Say which bake-off folder: 100x eval bakeoff {action} <dir>."
        )));
    };
    Ok(absolute(ctx, target))
}

fn json_line(ctx: &mut Ctx<'_>, value: &Value) {
    ctx.say(serde_json::to_string_pretty(value).unwrap_or_default());
}

fn receipt_path(dir: &Path, name: &str) -> PathBuf {
    dir.join("helper-receipts")
        .join(format!("{}.json", name.replace('/', "--")))
}

fn protocol_file(global: &Path) -> Result<PathBuf, Fail> {
    let file = global.join("evals/PROTOCOL.md");
    let text = crate::embedded::text("evals/PROTOCOL.md").unwrap_or_default();
    if fs::read_to_string(&file).ok().as_deref() != Some(text) {
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&file, text)?;
    }
    Ok(file)
}

fn triggers_command(ctx: &mut Ctx<'_>, parsed: &args::Parsed) -> CmdResult {
    let mut positionals = parsed.positionals.iter();
    let action = positionals.next().cloned().unwrap_or_default();
    let target = positionals.next().cloned();
    let set = parsed.value("set").unwrap_or("tune").to_owned();
    let file = parsed.value("file").map(|text| absolute(ctx, text));
    if action == "stage" {
        let Some(target) = target else {
            return Err(Fail::new(
                "Say where to write the files: 100x eval triggers stage <dir>.",
            ));
        };
        let dir = absolute(ctx, &target);
        let staged = stage(&dir, &set, file.as_deref(), &installed_skills())?;
        let answers = dir.join("answers.json");
        ctx.say(format!(
            "Staged {} {set} messages and {} skills in {}. Descriptions {}.\nA model answers with answers.json next to ask.md. Then run 100x eval triggers score {} --set {set}.",
            staged.prompts,
            staged.skills,
            dir.display(),
            staged.hash,
            answers.display()
        ));
        return Ok(0);
    }
    if action == "score" {
        let min = match parsed.value("min") {
            None => None,
            Some(raw) => {
                let number = js_number(raw);
                if !(0.0..=1.0).contains(&number) {
                    return Err(Fail::new(format!(
                        "--min takes a number from 0 to 1. Got \"{raw}\"."
                    )));
                }
                Some(number)
            }
        };
        if let Some(bundle) = parsed.value("bundle") {
            if target.is_some() || parsed.value("save").is_some() {
                return Err(Fail::new(
                    "--bundle works a saved run out again. It takes no answers file and no --save.",
                ));
            }
            let saved = read_json(&absolute(ctx, bundle), "the saved run")?;
            let result = replay_run(&saved, bundle)?;
            return report(
                ctx,
                &result,
                None,
                Some(format!(
                    "Worked out again from {bundle}. No look at the holdout was recorded."
                )),
                min,
                parsed.flag("all"),
                parsed.flag("json"),
            );
        }
        let Some(target) = target else {
            return Err(Fail::new(
                "Say which answers to score: 100x eval triggers score <answers.json>.",
            ));
        };
        let answers_file = absolute(ctx, &target);
        let text = fs::read_to_string(&answers_file)
            .map_err(|error| Fail::new(format!("Could not read {target}: {error}")))?;
        let parsed_answers: Value = serde_json::from_str(&text)
            .map_err(|error| Fail::new(format!("Could not read {target}: {error}")))?;
        let answers = if let Some(list) = parsed_answers.as_array() {
            if let Some(odd) = list.iter().position(|entry| {
                !entry.is_object() || !entry.get("id").is_some_and(Value::is_string)
            }) {
                return Err(Fail::new(format!(
                    "{target} entry {} is not {{ \"id\": \"<message id>\", \"skill\": \"<skill name or none>\" }}. Got {}.",
                    odd + 1,
                    serde_json::to_string(&list[odd]).unwrap_or_default()
                )));
            }
            let mut map = Map::new();
            for entry in list {
                map.insert(
                    entry
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    entry.get("skill").cloned().unwrap_or(Value::Null),
                );
            }
            Value::Object(map)
        } else if parsed_answers.is_object() {
            parsed_answers
        } else {
            return Err(Fail::new(format!(
                "{target} must map each message id to a skill name or \"none\"."
            )));
        };
        let skills = installed_skills();
        let triggers = load_triggers(file.as_deref(), &skills)?;
        let result = score_routing(&triggers, &answers, &set, &skills)?;
        if result.get("unanswered").and_then(Value::as_u64)
            == result.get("prompts").and_then(Value::as_u64)
        {
            return Err(Fail::new(format!(
                "None of the {} messages in the {set} set has an answer in {target}. Check that the file answers the {set} set.{}",
                result.get("prompts").and_then(Value::as_u64).unwrap_or(0),
                if set == "tune" {
                    ""
                } else {
                    " No look at the holdout was recorded."
                }
            )));
        }
        let look = if set == "tune" {
            None
        } else {
            Some(record_holdout_look(&ctx.global, &result)?)
        };
        let mut note = None;
        if let Some(save) = parsed.value("save") {
            let saved = freeze_run(routing::FreezeOptions {
                set: &set,
                answerer: parsed.value("model"),
                triggers: &triggers,
                answers: &answers,
                skills: &skills,
            })?;
            let path = absolute(ctx, save);
            let mut text = serde_json::to_string_pretty(&saved).unwrap_or_default();
            text.push('\n');
            fs::write(&path, text)?;
            note = Some(format!(
                "Saved this run in {save}. 100x eval triggers score --bundle {save} works the same numbers out again."
            ));
        }
        return report(
            ctx,
            &result,
            look,
            note,
            min,
            parsed.flag("all"),
            parsed.flag("json"),
        );
    }
    Err(Fail::new(format!(
        "{}: stage or score. Run `100x eval triggers --help`.",
        if action.is_empty() {
            "100x eval triggers needs a command".to_owned()
        } else {
            format!("100x eval triggers has no command called {action}")
        }
    )))
}

fn report(
    ctx: &mut Ctx<'_>,
    result: &Value,
    look: Option<usize>,
    note: Option<String>,
    min: Option<f64>,
    all: bool,
    json: bool,
) -> CmdResult {
    let accuracy = result.get("accuracy").and_then(Value::as_f64);
    let mut code = 0;
    if let (Some(min), Some(accuracy)) = (min, accuracy)
        && accuracy < min
    {
        code = 1;
    }
    if json {
        let mut body = result.clone();
        if let Some(look) = look {
            body["holdoutLook"] = json!(look);
        }
        json_line(ctx, &body);
        return Ok(code);
    }
    ctx.print(routing_report(result, look, all));
    if let Some(note) = note {
        ctx.say(note);
    }
    if let Some(min) = min {
        ctx.say(format!(
            "Accuracy {} against --min {}. {}",
            to_fixed(accuracy.unwrap_or(0.0), 3),
            number_text(min),
            if accuracy.unwrap_or(0.0) < min {
                "Under it."
            } else {
                "Meets it."
            }
        ));
    }
    Ok(code)
}

fn run_keys(config: &Value) -> Vec<String> {
    let briefs = config
        .get("briefs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let arms = config
        .get("arms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    briefs
        .flat_map(|brief| {
            let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
            arms.clone()
                .map(move |arm| format!("{id}/{}", arm.as_str().unwrap_or("")))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn status(ctx: &mut Ctx<'_>, dir: &Path) -> CmdResult {
    let config = load_config(dir)?;
    let where_ = paths(dir);
    let runs = if where_.runs.exists() {
        read_json(&where_.runs, "the run times")?
    } else {
        Value::Object(Map::new())
    };
    let order: Vec<String> = match config.get("order").and_then(Value::as_array) {
        Some(order) => order
            .iter()
            .map(|key| key.as_str().unwrap_or("").to_owned())
            .collect(),
        None => run_keys(&config),
    };
    let briefs = config
        .get("briefs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let arms: Vec<String> = config
        .get("arms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let mut built: Vec<(String, PathBuf, bool, Option<Value>)> = Vec::new();
    for brief in &briefs {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        for arm in &arms {
            let key = format!("{id}/{arm}");
            let folder = arm_folder(dir, &arms, id, arm);
            let ready = folder.join("index.html").exists();
            let run = runs.get(&key).cloned();
            built.push((key, folder, ready, run));
        }
    }
    let lookup = |key: &str| built.iter().find(|(name, _, _, _)| name == key);
    let mut lines = vec![format!(
        "Bake-off in {}. Arms {} and {}, {}, seed {}. The runs are listed in the order to run them.",
        dir.display(),
        arms.first().cloned().unwrap_or_default(),
        arms.get(1).cloned().unwrap_or_default(),
        plural(briefs.len(), "brief"),
        config.get("seed").and_then(Value::as_u64).unwrap_or(0)
    )];
    for key in &order {
        let Some((_, folder, ready, run)) = lookup(key) else {
            continue;
        };
        let relative = crate::paths::relative(dir, folder);
        let minutes = run
            .as_ref()
            .and_then(|run| run.get("minutes"))
            .and_then(Value::as_f64);
        let started = run
            .as_ref()
            .and_then(|run| run.get("startedAt"))
            .is_some_and(|value| !value.is_null());
        lines.push(format!(
            "  {:28} {}{}",
            key,
            if *ready {
                "index.html there".to_owned()
            } else {
                format!("no index.html in {relative}")
            },
            if let Some(minutes) = minutes {
                format!(", {}", duration(minutes))
            } else if started {
                ", running".to_owned()
            } else {
                String::new()
            }
        ));
    }
    if let Some(reason) = pinned_mismatch(&config) {
        lines.push(format!("Heads up: {reason}."));
    }
    let d = shell_path(dir);
    if !where_.key.exists() {
        let mut interrupted: Vec<String> = fs::read_dir(dir)
            .map(|entries| entries.flatten().collect::<Vec<fs::DirEntry>>())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with(".build-").then_some(name)
            })
            .collect();
        interrupted.sort();
        if !interrupted.is_empty() {
            lines.push(format!(
                "An earlier pairs run was interrupted and left {}. No key was sealed. Delete {} and run pairs again.",
                interrupted.join(", "),
                if interrupted.len() == 1 { "it" } else { "them" }
            ));
        }
        let running = order.iter().find(|key| {
            lookup(key).is_some_and(|(_, _, _, run)| {
                run.as_ref().is_some_and(|run| {
                    run.get("startedAt").is_some_and(|value| !value.is_null())
                        && run.get("finishedAt").is_none_or(Value::is_null)
                })
            })
        });
        let todo = order.iter().find(|key| {
            lookup(key).is_some_and(|(_, _, ready, run)| {
                !*ready
                    && !run.as_ref().is_some_and(|run| {
                        run.get("startedAt").is_some_and(|value| !value.is_null())
                    })
            })
        });
        let stop = |key: &str| {
            format!(
                "100x eval bakeoff mark {d} {key} stop --receipt {}",
                shell_path(&receipt_path(dir, &key.replace('/', "--")))
            )
        };
        if let Some(running) = running {
            lines.push(format!(
                "Next: {running} is running. When its helper ends, run:"
            ));
            lines.push(format!("  {}", stop(running)));
        } else if let Some(todo) = todo {
            let Some((_, folder, _, _)) = lookup(todo) else {
                unreachable!("a todo is built");
            };
            let name = todo.replace('/', "--");
            let task = dir.join("tasks").join(format!("{name}.md"));
            lines.push(format!("Next: start {todo}. Run these in order."));
            lines.push(format!("  100x eval bakeoff mark {d} {todo} start"));
            lines.push(format!(
                "  Start the helper with the spawn_subagent tool: cwd {}, model the one this machine allows, background: true. Its task is {}.",
                shell_path(folder),
                shell_path(&task)
            ));
            let saved = receipt_path(dir, &name);
            lines.push(format!(
                "  When it finishes, copy {}/receipts/<agent id>.json and its .seal to {} and {}.seal.",
                ctx.global.display(),
                shell_path(&saved),
                shell_path(&saved)
            ));
            lines.push(format!("  {}", stop(todo)));
        } else {
            let failed: Vec<&String> = order
                .iter()
                .filter(|key| {
                    lookup(key).is_some_and(|(_, _, ready, run)| {
                        !*ready
                            && run.as_ref().is_some_and(|run| {
                                run.get("finishedAt").is_some_and(|value| !value.is_null())
                            })
                    })
                })
                .collect();
            if !failed.is_empty() {
                lines.push(format!(
                    "{} ended with no index.html. That is a failed run and it stays in the count.",
                    failed
                        .iter()
                        .map(|key| key.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            lines.push(if failed.is_empty() {
                format!("Next: 100x eval bakeoff pairs {d}.")
            } else {
                format!("Next: 100x eval bakeoff pairs {d} --blank-missing. It shows the judge a blank page for each failed run and the report names it.")
            });
        }
    } else {
        let key = read_json(&where_.key, "the key")?;
        let items = key
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let total = items.len() * blind::ORDERS.len();
        let mut folders = Vec::new();
        for item in &items {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            for order in blind::ORDERS {
                folders.push(format!("{id}-{order}"));
            }
        }
        let waiting: Vec<&String> = folders
            .iter()
            .filter(|folder| !where_.judge.join(folder).join("verdict.json").exists())
            .collect();
        lines.push(format!(
            "Pairs built and the key is sealed. {} of {total} verdicts are in.",
            total - waiting.len()
        ));
        if let Some(reached) = if waiting.is_empty() {
            None
        } else {
            reach_of(dir, &ctx.global)
        } {
            lines.push(wrap(&reached, 96, "  "));
        }
        if waiting.is_empty() {
            lines.push(format!("Next: 100x eval bakeoff score {d}."));
        } else {
            let first = waiting[0];
            lines.push(
                "Next: point one fresh judge at each folder under judge/ that has no verdict.json, one at a time, and say nothing about which arm is which.".to_owned(),
            );
            lines.push(wrap(
                &format!(
                    "Waiting: {}.",
                    waiting
                        .iter()
                        .map(|folder| folder.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                96,
                "  ",
            ));
            lines.push(format!("For {first}, then for each of the others:"));
            lines.push(format!(
                "  Start the helper with the spawn_subagent tool: cwd {}, model the one this machine allows, background: true. Its task is \"Open this folder and follow ask.md in it.\".",
                shell_path(&where_.judge.join(first))
            ));
            let saved = receipt_path(dir, first);
            lines.push(format!(
                "  When it finishes, copy {}/receipts/<agent id>.json and its .seal to {} and {}.seal.",
                ctx.global.display(),
                shell_path(&saved),
                shell_path(&saved)
            ));
            lines.push(format!(
                "  100x eval bakeoff mark {d} judge/{first} stop --receipt {}",
                shell_path(&receipt_path(dir, first))
            ));
        }
    }
    ctx.say(lines.join("\n"));
    Ok(0)
}

fn model_params(model: &Value) -> String {
    model
        .get("params")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(id, value)| {
            format!(
                "{id} {}",
                match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn init_tail(heads: &str, browsers: &str, plan: &str) -> String {
    format!("{heads}\n{plan}{browsers}")
}

fn bakeoff_command(ctx: &mut Ctx<'_>, parsed: &args::Parsed) -> CmdResult {
    let mut positionals = parsed.positionals.iter();
    let action = positionals.next().cloned().unwrap_or_default();
    let target = positionals.next().cloned();
    let run_key = positionals.next().cloned();
    let run_action = positionals.next().cloned();
    if action == "init" {
        let dir = need_dir(ctx, target.as_ref(), "init")?;
        // Asks Distill to write a sealed receipt for every subagent it runs,
        // in any mode, so the arms and judges have one to copy.
        let receipts = ctx.global.join("receipts");
        fs::create_dir_all(&receipts)?;
        fs::write(receipts.join(".bakeoff"), "")?;
        let file = parsed.value("briefs").map(|text| absolute(ctx, text));
        let all = match &file {
            Some(file) => read_json(file, "the briefs")?,
            None => {
                serde_json::from_str(crate::embedded::text("evals/briefs.json").unwrap_or_default())
                    .map_err(|error| Fail::new(format!("Could not read the briefs: {error}")))?
            }
        };
        let list = match all.get("briefs") {
            Some(briefs) => briefs.clone(),
            None => all.clone(),
        };
        let list = list.as_array().cloned().ok_or_else(|| {
            Fail::new(format!(
                "{} must hold a list of briefs, or an object with a \"briefs\" list. Each brief is {{ id, title, text }}.",
                file.as_ref()
                    .map_or_else(|| "evals/briefs.json".to_owned(), |file| file.display().to_string())
            ))
        })?;
        let first = match parsed.value("first") {
            None => list.len(),
            Some(raw) => {
                let number = js_number(raw);
                if number.fract() != 0.0 || number < 1.0 || number as usize > list.len() {
                    return Err(Fail::new(format!(
                        "--first takes a whole number from 1 to {}. Got \"{raw}\".",
                        list.len()
                    )));
                }
                number as usize
            }
        };
        if first < 1 || first > list.len() {
            return Err(Fail::new(format!(
                "--first takes a whole number from 1 to {}. Got \"undefined\".",
                list.len()
            )));
        }
        let briefs = list[..first].to_vec();
        let mut notes = Vec::new();
        for entry in parsed.values("note") {
            let parts: Vec<&str> = entry.split('=').collect();
            let (Some(arm), Some(file)) = (parts.first().copied(), parts.get(1).copied()) else {
                return Err(Fail::new(format!(
                    "--note takes <arm>=<file>. Got \"{entry}\"."
                )));
            };
            if arm.is_empty() || file.is_empty() {
                return Err(Fail::new(format!(
                    "--note takes <arm>=<file>. Got \"{entry}\"."
                )));
            }
            let text = fs::read_to_string(absolute(ctx, file))?;
            notes.push((arm.to_owned(), text));
        }
        let arms = match parsed.value("arms").filter(|raw| !raw.is_empty()) {
            Some(raw) => raw.split(',').map(str::to_owned).collect::<Vec<_>>(),
            None => DEFAULT_ARMS.iter().map(|arm| (*arm).to_owned()).collect(),
        };
        if arms.len() != 2 {
            return Err(Fail::new(format!(
                "A bake-off compares exactly two arms, named with lowercase letters, digits and hyphens. Got {}.",
                serde_json::to_string(&arms).unwrap_or_default()
            )));
        }
        let minutes = number_flag("minutes", parsed.value("minutes"), false, true)?;
        if let Some(minutes) = minutes
            && minutes.fract() != 0.0
        {
            return Err(Fail::new("--minutes takes a whole number above 0."));
        }
        let seed = number_flag("seed", parsed.value("seed"), true, false)?.map(|seed| seed as u64);
        let made = init_bakeoff(
            &dir,
            &ctx.global,
            InitOptions {
                briefs: &briefs,
                arms: arms.clone(),
                seed,
                notes: &notes,
                minutes: minutes.unwrap_or(20.0) as u64,
                pin: parsed.flag("pin"),
            },
        )?;
        let words_in_path = path_words(&dir, &leak_patterns(&arms, &[], true));
        let protocol = protocol_file(&ctx.global)?;
        let pinned = made.pinned.as_ref().map_or(String::new(), |pin| {
            format!(
                "\nThe skill is pinned at {} (Distill {}): this build embeds one fixed skill version, so the second arm runs it.",
                pin.hash, pin.version
            )
        });
        let browsers = if crate::shots::find_browser().is_some() {
            String::new()
        } else {
            format!(
                "\nBrowsers: none is installed, and the pairs step photographs every page. {}",
                crate::shots::BROWSER_CHOICES
            )
        };
        let heads = if words_in_path.is_empty() {
            String::new()
        } else {
            format!(
                "\nHeads up: the path to this folder holds {}, and the tasks and the judge see it. Make the bake-off in a neutral folder instead.",
                words_in_path.join(", ")
            )
        };
        ctx.say(format!(
            "Bake-off made in {}, seed {}. {} task files are under tasks/. Each task names the folder its arm works in, arm-1 for {} and arm-2 for {}, and that arm leaves index.html there.\nProtocol: {}. Read it before the first arm starts.{pinned}\nRun the arms one at a time in this order: {}.{}",
            dir.display(),
            made.seed,
            made.tasks.len(),
            arms[0],
            arms[1],
            protocol.display(),
            made.order.join(", "),
            init_tail(
                &heads,
                &browsers,
                &wrap(&plan_text(briefs.len() as u64, None, &ctx.global), 110, "")
            )
        ));
        return Ok(0);
    }
    if action == "mark" {
        let dir = need_dir(ctx, target.as_ref(), "mark")?;
        let receipt = parsed.value("receipt").map(|text| absolute(ctx, text));
        let done = mark_run(
            &dir,
            &ctx.global,
            MarkOptions {
                key: run_key.as_deref(),
                action: run_action.as_deref(),
                model: parsed.value("model"),
                ran: parsed.value("ran"),
                source: parsed.value("source"),
                tokens: number_flag("tokens", parsed.value("tokens"), true, false)?
                    .map(|tokens| tokens as u64),
                receipt: receipt.as_deref(),
                now: Utc::now(),
            },
        )?;
        let key = done.get("key").and_then(Value::as_str).unwrap_or("");
        let minutes = done.get("minutes").and_then(Value::as_f64);
        let receipt_note = receipt.map_or(String::new(), |_| {
            let model = done.get("model").cloned().unwrap_or(Value::Null);
            let params = model_params(&model);
            format!(
                ". Receipt kept in {}, {} ran{}",
                paths(&dir)
                    .receipts
                    .join(format!("{}.json", key.replace('/', "__")))
                    .display(),
                model.get("ran").and_then(Value::as_str).unwrap_or(""),
                if params.is_empty() {
                    String::new()
                } else {
                    format!(" at {params}")
                }
            )
        });
        ctx.say(format!(
            "{key} {}{}{receipt_note}.",
            if run_action.as_deref() == Some("start") {
                "started"
            } else {
                "stopped"
            },
            minutes.map_or(String::new(), |minutes| format!(", {}", duration(minutes)))
        ));
        return Ok(0);
    }
    if action == "pairs" {
        let dir = need_dir(ctx, target.as_ref(), "pairs")?;
        let edits = parsed.values("edit").to_vec();
        let global = ctx.global.clone();
        let built = {
            let mut progress = |line: &str| ctx.say(line);
            build_pairs(
                &dir,
                &global,
                blind::BuildOptions {
                    capture: !parsed.flag("no-capture"),
                    allow: parsed.values("allow").to_vec(),
                    blank: parsed.flag("blank-missing"),
                    edits: edits.clone(),
                    progress: &mut progress,
                },
            )?
        };
        let mut out = format!(
            "Built {} pairs ({} judge folders), scanned {} text and {} binary files, found no arm name in them{}. Key sealed, sha256 {}.{}",
            built.pairs,
            built.packs,
            built.scanned,
            built.binary,
            if parsed.flag("no-capture") {
                ""
            } else {
                " or in the text the pages showed when they ran"
            },
            built.hash,
            if edits.is_empty() {
                String::new()
            } else {
                format!(
                    " {} recorded, and the score will say so.",
                    plural(edits.len(), "hand edit")
                )
            }
        );
        if !built.blank.is_empty() {
            out.push_str(&format!(
                "\n{} run{} left no page, so the judge sees a blank page for {}. Log that now. The report names {}.",
                built.blank.len(),
                if built.blank.len() == 1 { "" } else { "s" },
                built.blank.join(", "),
                if built.blank.len() == 1 { "it" } else { "them" }
            ));
        }
        if !built.path_words.is_empty() {
            out.push_str(&format!(
                "\nHeads up: the path to the judge folders holds {}, and a judge sees its path. Move the whole folder somewhere neutral before judging, or the report will say it did.",
                built.path_words.join(", ")
            ));
        }
        out.push_str(&format!(
            "\nLog that hash now, before any judge starts: 100x log review \"bake-off key sealed\" \"the key is hashed before judging\" \"sha256 {}\".\nPoint each judge only at one folder under {}, and ask it to write verdict.json there.",
            built.hash,
            paths(&dir).judge.display()
        ));
        ctx.say(out);
        return Ok(0);
    }
    if action == "status" {
        return status(ctx, &need_dir(ctx, target.as_ref(), "status")?);
    }
    if action == "gallery" {
        let dir = need_dir(ctx, target.as_ref(), "gallery")?;
        let Some(out) = parsed.value("out") else {
            return Err(Fail::new(
                "Say where the pictures and the report go: 100x eval bakeoff gallery <dir> --out <folder>.",
            ));
        };
        let out = absolute(ctx, out);
        let global = ctx.global.clone();
        let built = {
            let mut progress = |line: &str| ctx.say(line);
            pictures::build_pictures(&dir, &global, &out, &mut progress)?
        };
        let code = if built
            .result
            .get("verdict")
            .and_then(|verdict| verdict.get("withheld"))
            == Some(&Value::Bool(true))
        {
            2
        } else {
            0
        };
        let closing = format!(
            "Wrote {}, {} and report.md in {}.",
            plural(built.pictures.len(), "picture"),
            plural(built.screens, "full-size screen"),
            out.display()
        );
        let page = screen::bakeoff_screen(
            &built.result,
            screen::ScreenOptions {
                dir: &dir,
                written: None,
                asked: false,
                closing: Some(closing),
            },
        );
        ctx.print(format!("{}\n", page.trim_end()));
        return Ok(code);
    }
    if action == "score" {
        let dir = need_dir(ctx, target.as_ref(), "score")?;
        let result = score_bakeoff(
            &dir,
            &ctx.global,
            ScoreOptions {
                min_decisive: MIN_DECISIVE,
            },
        )?;
        let report = bakeoff_report(&result, &load_config(&dir)?);
        let mut kept = None;
        let mut written = None;
        if !parsed.flag("no-write") {
            let outcome = (|| -> std::io::Result<()> {
                fs::write(dir.join("report.md"), &report)?;
                let mut text = serde_json::to_string_pretty(&result).unwrap_or_default();
                text.push('\n');
                fs::write(dir.join("result.json"), text)
            })();
            match outcome {
                Ok(()) => written = Some(dir.join("report.md")),
                Err(error) => {
                    kept = Some(report_write_note(&dir, &error));
                }
            }
        }
        let withheld = result
            .get("verdict")
            .and_then(|verdict| verdict.get("withheld"))
            == Some(&Value::Bool(true));
        let code = if withheld { 2 } else { 0 };
        if parsed.flag("json") {
            json_line(ctx, &result);
        } else {
            let page = screen::bakeoff_screen(
                &result,
                screen::ScreenOptions {
                    dir: &dir,
                    written: written.as_deref(),
                    asked: parsed.flag("no-write"),
                    closing: None,
                },
            );
            ctx.print(format!("{}\n", page.trim_end()));
        }
        if let Some(kept) = kept {
            if parsed.flag("json") {
                ctx.warn(kept);
            } else {
                ctx.say(kept);
            }
        }
        return Ok(code);
    }
    Err(Fail::new(format!(
        "{}: init, mark, pairs, status, score or gallery. Run `100x eval bakeoff --help`.",
        if action.is_empty() {
            "100x eval bakeoff needs a command".to_owned()
        } else {
            format!("100x eval bakeoff has no command called {action}")
        }
    )))
}

const OPTIONS: &[args::Opt] = &[
    ("set", true),
    ("file", true),
    ("min", true),
    ("json", false),
    ("briefs", true),
    ("arms", true),
    ("seed", true),
    ("minutes", true),
    ("note", true),
    ("model", true),
    ("ran", true),
    ("source", true),
    ("tokens", true),
    ("no-capture", false),
    ("out", true),
    ("first", true),
    ("pin", false),
    ("allow", true),
    ("edit", true),
    ("save", true),
    ("bundle", true),
    ("blank-missing", false),
    ("receipt", true),
    ("no-write", false),
    ("all", false),
];

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let Some(area) = argv.first().cloned() else {
        ctx.say(help::eval_help(&[]).trim_end());
        return Ok(0);
    };
    let rest = &argv[1..];
    if area == "help" {
        let words: Vec<String> = rest
            .iter()
            .filter(|word| !word.starts_with('-'))
            .cloned()
            .collect();
        ctx.say(help::eval_help(&words).trim_end());
        return Ok(0);
    }
    if area == "--version" || area == "-v" {
        return Err(Fail::new(
            "100x eval has no version of its own. `100x --version` prints it.",
        ));
    }
    if area.starts_with('-') {
        return Err(Fail::new(format!(
            "100x eval takes triggers or bakeoff first, and then a command. {area} has no meaning here. Run `100x eval --help`."
        )));
    }
    let first_word = rest.iter().find(|word| !word.starts_with('-')).cloned();
    let where_ = format!(
        "100x eval {area}{}",
        first_word.map_or(String::new(), |word| format!(" {word}"))
    );
    let parsed = args::parse(rest, OPTIONS, true).map_err(|fail| {
        Fail::new(format!(
            "{}. The flags {where_} takes are in `{where_} --help`.",
            fail.message.split(". ").next().unwrap_or(&fail.message)
        ))
    })?;
    if parsed.positionals.first().map(String::as_str) == Some("help")
        && matches!(area.as_str(), "triggers" | "bakeoff")
    {
        let mut words = vec![area.clone()];
        words.extend(parsed.positionals.iter().skip(1).cloned());
        ctx.say(help::eval_help(&words).trim_end());
        return Ok(0);
    }
    if area == "triggers" {
        return triggers_command(ctx, &parsed);
    }
    if area == "bakeoff" {
        return bakeoff_command(ctx, &parsed);
    }
    Err(Fail::new(format!(
        "100x eval takes triggers or bakeoff, and {area} is neither. Run `100x eval --help`."
    )))
}

/// What the score says when its two report files could not be written.
fn report_write_note(dir: &Path, error: &std::io::Error) -> String {
    format!(
        "report.md and result.json were not written in {} ({}). The counts above are the same.",
        dir.display(),
        crate::seal::error_code(error)
    )
}

/// The score the gallery and the tests read, so the module has one entry point.
pub fn score_dir(dir: &Path, global: &Path) -> Result<Value, Fail> {
    score_bakeoff(
        dir,
        global,
        ScoreOptions {
            min_decisive: MIN_DECISIVE,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run_eval(cwd: &Path, global: &Path, argv: &[&str]) -> (i32, String, String) {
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
            match run(&mut ctx, &argv) {
                Ok(code) => code,
                Err(fail) => {
                    let _ = writeln!(ctx.err, "{}", fail.message);
                    fail.code
                }
            }
        };
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    fn pages(dir: &Path, briefs: &[&str]) {
        for brief in briefs {
            for arm in ["arm-1", "arm-2"] {
                let folder = dir.join("arms").join(brief).join(arm);
                fs::create_dir_all(&folder).expect("arm");
                let word = if arm == "arm-1" { "one" } else { "two" };
                fs::write(
                    folder.join("index.html"),
                    format!("<!doctype html><body><h1>{brief} {word}</h1></body>"),
                )
                .expect("page");
            }
        }
    }

    fn key_of(dir: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(dir.join("key.json")).expect("key")).expect("json")
    }

    fn write_verdicts(dir: &Path, choose: impl Fn(&Value, &str) -> String) {
        let key = key_of(dir);
        for item in key["items"].as_array().expect("items") {
            let id = item["id"].as_str().expect("id");
            for order in blind::ORDERS {
                let folder = dir.join("judge").join(format!("{id}-{order}"));
                let ask = fs::read_to_string(folder.join("ask.md")).expect("ask");
                let sealed = ask
                    .split("sealed\": \"")
                    .nth(1)
                    .map(|rest| rest[..16].to_owned())
                    .unwrap_or_default();
                let winner = choose(item, order);
                crate::jsonfile::write(
                    &folder.join("verdict.json"),
                    &json!({ "winner": winner, "why": "The better page.", "sealed": sealed }),
                )
                .expect("verdict");
            }
        }
    }

    fn clean_win(item: &Value, order: &str) -> String {
        let side = if order == blind::ORDERS[0] {
            item["first"].as_str().unwrap_or("")
        } else {
            item["second"].as_str().unwrap_or("")
        };
        match item["kind"].as_str().unwrap_or("") {
            "planted" => {
                if side == "intact" {
                    "A".to_owned()
                } else {
                    "B".to_owned()
                }
            }
            "identical" => "tie".to_owned(),
            _ => {
                if side == "skill-on" {
                    "A".to_owned()
                } else {
                    "B".to_owned()
                }
            }
        }
    }

    #[test]
    fn an_empty_arms_value_uses_the_default_arms() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let (code, out, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--first",
                "1",
                "--arms",
                "",
            ],
        );
        assert_eq!(code, 0, "stderr: {err}");
        assert!(
            out.contains("arm-1 for skill-off and arm-2 for skill-on"),
            "{out}"
        );
        assert!(dir.join("tasks/lighthouse-idle--skill-on.md").exists());
    }

    #[test]
    fn an_empty_briefs_list_is_refused_like_a_first_out_of_range() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let briefs = temp.path().join("empty.json");
        fs::write(&briefs, "[]\n").expect("briefs");
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--briefs",
                briefs.to_str().expect("briefs"),
            ],
        );
        assert_eq!(code, 1, "stderr: {err}");
        assert!(
            err.contains("--first takes a whole number from 1 to 0. Got \"undefined\"."),
            "stderr: {err}"
        );
    }

    #[test]
    fn init_writes_a_task_per_brief_and_arm_and_refuses_a_second_init() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let (code, out, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--first",
                "2",
                "--seed",
                "5",
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert!(out.contains(
            "Each task names the folder its arm works in, arm-1 for skill-off and arm-2 for skill-on"
        ));
        let off = fs::read_to_string(dir.join("tasks/lighthouse-idle--skill-off.md")).expect("off");
        let on = fs::read_to_string(dir.join("tasks/lighthouse-idle--skill-on.md")).expect("on");
        assert!(!off.contains("## Method"));
        assert!(on.starts_with("# Task"));
        assert!(dir.join("arms/lighthouse-idle/arm-2").is_dir());
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &["bakeoff", "init", dir.to_str().expect("dir")],
        );
        assert_eq!(code, 1);
        assert!(err.contains("already holds a bake-off"));
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                temp.path().join("x").to_str().expect("x"),
                "--arms",
                "a,b,c",
            ],
        );
        assert_eq!(code, 1);
        assert!(err.contains("exactly two arms"));
    }

    #[test]
    fn pairs_swaps_the_sides_adds_both_controls_and_draws_the_same_key_for_one_seed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let run = |dir: &Path| {
            let (code, _, err) = run_eval(
                temp.path(),
                &global,
                &[
                    "bakeoff",
                    "init",
                    dir.to_str().expect("dir"),
                    "--first",
                    "2",
                    "--seed",
                    "5",
                ],
            );
            assert_eq!(code, 0, "{err}");
            pages(dir, &["lighthouse-idle", "coffee-dashboard"]);
            let (code, _, err) = run_eval(
                temp.path(),
                &global,
                &[
                    "bakeoff",
                    "pairs",
                    dir.to_str().expect("dir"),
                    "--no-capture",
                ],
            );
            assert_eq!(code, 0, "{err}");
        };
        let dir = temp.path().join("one");
        run(&dir);
        let key = key_of(&dir);
        assert_eq!(key["items"].as_array().map(Vec::len), Some(4));
        let kinds: Vec<&str> = key["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["kind"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(kinds.iter().filter(|kind| **kind == "real").count(), 2);
        assert!(kinds.contains(&"planted") && kinds.contains(&"identical"));
        assert_eq!(fs::read_dir(dir.join("judge")).expect("judge").count(), 8);
        let real = key["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["kind"] == "real")
            .expect("real");
        let id = real["id"].as_str().expect("id");
        let read = |pack: &str, side: &str| {
            fs::read_to_string(dir.join("judge").join(pack).join(side).join("index.html"))
                .expect("page")
        };
        assert_eq!(
            read(&format!("{id}-o1"), "A"),
            read(&format!("{id}-o2"), "B"),
            "the page in A in the first order is in B in the second"
        );
        assert_ne!(
            read(&format!("{id}-o1"), "A"),
            read(&format!("{id}-o1"), "B")
        );
        let sealed = fs::read_to_string(dir.join("key.sha256")).expect("seal");
        let key_bytes = fs::read(dir.join("key.json")).expect("bytes");
        assert_eq!(
            sealed.split_whitespace().next(),
            Some(receipt::sha256_hex(&key_bytes).as_str())
        );
        let second = temp.path().join("two");
        run(&second);
        assert_eq!(
            fs::read_to_string(dir.join("key.json")).expect("a"),
            fs::read_to_string(second.join("key.json")).expect("b")
        );
    }

    #[test]
    fn a_leak_is_refused_with_the_file_and_line_and_leaves_no_key_and_allow_lets_it_pass() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--first",
                "2",
                "--seed",
                "5",
            ],
        );
        pages(&dir, &["lighthouse-idle", "coffee-dashboard"]);
        let target = dir.join("arms/coffee-dashboard/arm-1/index.html");
        fs::write(
            &target,
            "<!doctype html><body>\n<!-- built by the skill-off agent --></body>",
        )
        .expect("leak");
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                dir.to_str().expect("dir"),
                "--no-capture",
            ],
        );
        assert_eq!(code, 1);
        assert!(
            err.contains(
                "The blind is broken. A judge would see the skill or an arm named in 1 place:"
            ),
            "{err}"
        );
        assert!(
            err.contains("arms/coffee-dashboard/arm-1/index.html:2"),
            "{err}"
        );
        assert!(err.contains("(in 2 judge folders)"), "{err}");
        assert!(!dir.join("key.json").exists());
        assert!(!dir.join("judge").exists());
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                dir.to_str().expect("dir"),
                "--no-capture",
                "--allow",
                "skill-off",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let leak = serde_json::from_str::<Value>(
            &fs::read_to_string(dir.join("leakscan.json")).expect("leak scan"),
        )
        .expect("json");
        assert_eq!(leak["allowed"], json!(["skill-off"]));
    }

    #[test]
    fn a_run_with_no_page_needs_blank_missing_and_the_blank_page_names_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--first",
                "1",
                "--seed",
                "5",
            ],
        );
        pages(&dir, &["lighthouse-idle"]);
        fs::remove_file(dir.join("arms/lighthouse-idle/arm-1/index.html")).expect("remove");
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                dir.to_str().expect("dir"),
                "--no-capture",
            ],
        );
        assert_eq!(code, 1);
        assert!(err.contains("have no index.html yet"), "{err}");
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                dir.to_str().expect("dir"),
                "--no-capture",
                "--blank-missing",
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert!(!dir.join("arms/lighthouse-idle/arm-1/index.html").exists());
        let key = key_of(&dir);
        assert_eq!(
            key["blank"],
            json!([{ "brief": "lighthouse-idle", "arm": "skill-off" }])
        );
    }

    #[test]
    fn six_wins_are_p_zero_point_zero_three_one_two_five_and_a_judge_that_always_says_a_is_not_trusted()
     {
        let briefs = [
            "lighthouse-idle",
            "coffee-dashboard",
            "dog-walking-lisbon",
            "habit-tracker",
            "recipe-scaler",
            "pricing-page",
        ];
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--first",
                "6",
                "--seed",
                "7",
            ],
        );
        pages(&dir, &briefs);
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                dir.to_str().expect("dir"),
                "--no-capture",
            ],
        );
        write_verdicts(&dir, clean_win);
        let result = score_dir(&dir, &global).expect("score");
        assert_eq!(result["wins"]["skill-on"], 6);
        assert_eq!(result["wins"]["skill-off"], 0);
        assert_eq!(result["decisive"], 6);
        assert_eq!(result["p"], 0.03125);
        assert_eq!(result["judgeTrusted"], true);
        let interval = result["interval"].as_array().expect("interval");
        assert!((interval[0].as_f64().expect("low") - 0.6097).abs() < 1e-4);
        assert_eq!(interval[1], 1);
        assert_eq!(result["verdict"]["word"], "not shown");
        assert_eq!(result["verdict"]["withheld"], true);

        let all_a = temp.path().join("flat");
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                all_a.to_str().expect("dir"),
                "--first",
                "6",
                "--seed",
                "7",
            ],
        );
        pages(&all_a, &briefs);
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                all_a.to_str().expect("dir"),
                "--no-capture",
            ],
        );
        write_verdicts(&all_a, |_, _| "A".to_owned());
        let flat = score_dir(&all_a, &global).expect("score");
        assert_eq!(flat["decisive"], 0);
        assert_eq!(flat["flips"], 6);
        assert_eq!(
            flat["positionBias"],
            json!({ "side": "A", "of": 16, "times": 16 })
        );
        assert_eq!(flat["judgeTrusted"], false);
        assert_eq!(flat["verdict"]["withheld"], true);
        assert!(flat["verdict"]["reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|reason| reason.contains("did not pick the intact page over its blurred copy")));
    }

    #[test]
    fn a_changed_key_is_refused_and_a_missing_verdict_withholds_the_word() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--first",
                "2",
                "--seed",
                "5",
            ],
        );
        pages(&dir, &["lighthouse-idle", "coffee-dashboard"]);
        run_eval(
            temp.path(),
            &global,
            &[
                "bakeoff",
                "pairs",
                dir.to_str().expect("dir"),
                "--no-capture",
            ],
        );
        write_verdicts(&dir, clean_win);
        let victim = key_of(&dir)["items"][0]["id"]
            .as_str()
            .expect("id")
            .to_owned();
        fs::remove_file(
            dir.join("judge")
                .join(format!("{victim}-o2"))
                .join("verdict.json"),
        )
        .expect("remove");
        let result = score_dir(&dir, &global).expect("score");
        assert_eq!(result["verdict"]["withheld"], true);
        assert!(
            result["verdict"]["reasons"][0]
                .as_str()
                .unwrap_or("")
                .contains("missing or unreadable")
        );
        fs::write(dir.join("key.json"), " ").expect("edit");
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &["bakeoff", "score", dir.to_str().expect("dir")],
        );
        assert_eq!(code, 1);
        assert!(
            err.contains("The key changed after it was sealed."),
            "{err}"
        );
    }

    #[test]
    fn routing_stage_score_and_a_bundle_replay_read_the_same_number() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let file = temp.path().join("triggers.json");
        fs::write(
            &file,
            serde_json::to_string(&json!({
                "distractors": [{"name": "api-docs", "description": "Write API docs."}],
                "prompts": [
                    {"id": "p-001", "set": "tune", "text": "make a prototype", "expect": "100x"},
                    {"id": "p-002", "set": "tune", "text": "rename the files", "expect": null, "near": "100x"},
                    {"id": "p-003", "set": "holdout", "text": "build a game", "expect": "100x"}
                ]
            }))
            .expect("json"),
        )
        .expect("write");
        let staged = temp.path().join("stage");
        let (code, out, err) = run_eval(
            temp.path(),
            &global,
            &[
                "triggers",
                "stage",
                staged.to_str().expect("dir"),
                "--file",
                file.to_str().expect("file"),
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert!(
            out.contains("Staged 2 tune messages and 16 skills"),
            "{out}"
        );
        assert!(staged.join("ask.md").is_file());
        let answers = temp.path().join("answers.json");
        fs::write(&answers, r#"{"p-001":"100x","p-002":"none"}"#).expect("answers");
        let saved = temp.path().join("run.json");
        let (code, out, err) = run_eval(
            temp.path(),
            &global,
            &[
                "triggers",
                "score",
                answers.to_str().expect("answers"),
                "--file",
                file.to_str().expect("file"),
                "--json",
                "--save",
                saved.to_str().expect("save"),
            ],
        );
        assert_eq!(code, 0, "{err}");
        let scored: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(scored["correct"], 2);
        assert_eq!(scored["accuracy"], 1);
        assert!(saved.is_file());
        let (code, out, _) = run_eval(
            temp.path(),
            &global,
            &[
                "triggers",
                "score",
                "--bundle",
                saved.to_str().expect("bundle"),
                "--json",
            ],
        );
        assert_eq!(code, 0);
        let replayed: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(replayed["correct"], 2);
        assert_eq!(replayed["accuracy"], 1);
        let holdout = temp.path().join("holdout.json");
        fs::write(&holdout, r#"{"p-003":"100x"}"#).expect("answers");
        let (code, out, _) = run_eval(
            temp.path(),
            &global,
            &[
                "triggers",
                "score",
                holdout.to_str().expect("answers"),
                "--file",
                file.to_str().expect("file"),
                "--set",
                "holdout",
            ],
        );
        assert_eq!(code, 0);
        assert!(
            out.contains("This is the first look at the holdout."),
            "{out}"
        );
        assert!(global.join("evals/holdout-looks.tsv").is_file());
    }

    #[test]
    fn an_answers_file_is_read_from_the_context_cwd() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let file = temp.path().join("triggers.json");
        fs::write(
            &file,
            serde_json::to_string(&json!({
                "distractors": [{"name": "api-docs", "description": "Write API docs."}],
                "prompts": [
                    {"id": "p-001", "set": "tune", "text": "make a prototype", "expect": "100x"}
                ]
            }))
            .expect("json"),
        )
        .expect("write");
        let staged = temp.path().join("stage");
        let (code, _, err) = run_eval(
            temp.path(),
            &global,
            &[
                "triggers",
                "stage",
                staged.to_str().expect("dir"),
                "--file",
                file.to_str().expect("file"),
            ],
        );
        assert_eq!(code, 0, "{err}");
        fs::write(staged.join("answers.json"), r#"{"p-001":"100x"}"#).expect("answers");
        let (code, out, err) = run_eval(
            &staged,
            &global,
            &[
                "triggers",
                "score",
                "answers.json",
                "--file",
                file.to_str().expect("file"),
                "--json",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let scored: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(scored["correct"], 1);
    }

    #[test]
    fn the_browser_note_follows_the_plan() {
        let text = init_tail("\nHeads up: path", "\nBrowsers: none", "PLAN");
        let plan = text.find("PLAN").expect("plan");
        let browsers = text.find("Browsers: none").expect("browsers");
        assert!(plan < browsers, "{text}");
    }

    #[test]
    fn a_note_splits_at_every_equals_and_refuses_an_empty_part() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cwd = temp.path();
        let global = cwd.join("global");
        let briefs = json!([{ "id": "b-1", "title": "B", "text": "Make a clock." }]);
        fs::write(cwd.join("briefs.json"), briefs.to_string()).expect("briefs");
        fs::write(cwd.join("b"), "FROM-B\n").expect("b");
        fs::write(cwd.join("b=c"), "FROM-BC\n").expect("b=c");
        let dir = cwd.join("run");
        let (code, _, err) = run_eval(
            cwd,
            &global,
            &[
                "bakeoff",
                "init",
                dir.to_str().expect("dir"),
                "--briefs",
                "briefs.json",
                "--note",
                "skill-on=b=c",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let task = fs::read_to_string(dir.join("tasks/b-1--skill-on.md")).expect("task");
        assert!(task.contains("FROM-B"), "{task}");
        assert!(!task.contains("FROM-BC"), "{task}");
        let empty = cwd.join("run-empty");
        let (code, _, err) = run_eval(
            cwd,
            &global,
            &[
                "bakeoff",
                "init",
                empty.to_str().expect("dir"),
                "--briefs",
                "briefs.json",
                "--note",
                "skill-on=",
            ],
        );
        assert_eq!(code, 1, "{err}");
        assert!(
            err.contains("--note takes <arm>=<file>. Got \"skill-on=\"."),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_report_write_failure_names_the_os_code() {
        let error = std::io::Error::from_raw_os_error(13);
        let note = report_write_note(Path::new("/tmp/run"), &error);
        assert!(note.contains("(EACCES)"), "{note}");
    }
}
