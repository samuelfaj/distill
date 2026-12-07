// Modified for Distill by Samuel Fajreldines, 2026.
//! The `100x config` command (upstream `lib/commands/config.mjs`).

use serde_json::{Value, json};

use crate::{CmdResult, Ctx, Fail, args};

use super::{
    GRIND_LIMIT, GRIND_STALL, PRESET_KEYS, PRESETS, ROLES, apply_role, defaults, get_path,
    helper::helper_target, is_known_path, judge_calls, load, merge, parse_options, preset_of,
    set_path, target_for, unset_path, usual_value, write_scope,
};

pub const USAGE: &str = "
100x config
100x config print [--sources]
100x config get <path>
100x config set <path> <value> --global | --local
100x config unset <path> --global | --local
100x config path
100x config validate
100x config role <builder|review|fallback|quick|overnight> --model <id> [--provider <instance>] [--option id=value ...] --global | --local
100x config role <builder|fallback|quick|overnight> --clear --global | --local
100x config target <builder|review|fallback|quick|overnight>
100x config preset [lite|medium|standard] --global | --local

`100x config` alone says in plain words who judges, who builds and how much polish. `print` is every setting as the tool reads it, as JSON.

Layers, lowest to highest. Built-in defaults, ~/.distill/x100/config.json (global), <project>/.100x/config.json (local).
Values are JSON when they parse as JSON, otherwise plain strings. Example.
  100x config set review.model <model-id> --global
  100x config set polish.passes 5 --local

A preset moves a few settings together. `lite` is for a small plan: one polish pass, two judge rounds (the code, then
the ship test) and two features built ahead, so a run makes about 3 judge calls and not 8. `standard` takes those three
settings back to the usual. `medium` is in between: two polish passes, three judge rounds and three features built ahead, about
5 judge calls a run. None of them touches your models, the judge, the one careful test or the proof checks.
  100x config preset lite --global
  100x config preset standard --local

A role is one model and its options. `role` writes the whole role in one step, and sets any option the layers below
define but the new model does not take to null, so an old key never reaches the new model. `target` prints the
`target` object to pass to your app's subagent tool. An empty object means the child uses the thread's own model.
  100x config role review --provider <app-provider> --model <model-id> --option effort=max --option contextWindow=300k --global
  100x config role quick --model <model-id> --local
";

fn scope_of(parsed: &args::Parsed) -> Result<&'static str, Fail> {
    if parsed.flag("global") == parsed.flag("local") {
        return Err(Fail::new("Pick one scope. Use --global or --local."));
    }
    Ok(if parsed.flag("global") {
        "global"
    } else {
        "local"
    })
}

fn json_line(value: Option<&Value>) -> String {
    super::json_or_undefined(value)
}

fn files_json(files: &super::Files) -> Value {
    json!({
        "global": files.global.to_string_lossy(),
        "local": files.local.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "projectRoot": files.project_root.as_ref().map(|path| path.to_string_lossy().into_owned()),
    })
}

fn review_notes(
    key: &str,
    scope: &str,
    cwd: &std::path::Path,
    global: &std::path::Path,
) -> Result<Vec<String>, Fail> {
    if key == "review.command" {
        return Ok(vec!["This command runs by itself, with approvals off and with your permissions. Use it on projects you wrote, never on one someone sent you.".to_owned()]);
    }
    let loaded = load(cwd, global)?;
    let here = scope == "local";
    let now = if here {
        loaded
            .effective
            .get("review")
            .cloned()
            .unwrap_or(Value::Null)
    } else {
        merge(&loaded.defaults, &loaded.global)
            .get("review")
            .cloned()
            .unwrap_or(Value::Null)
    };
    let usual = |dotted: &str| {
        if here {
            usual_value(cwd, global, dotted).ok().flatten()
        } else {
            get_path(&loaded.defaults, dotted).cloned()
        }
    };
    let truthy = |value: Option<&Value>| match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
        _ => false,
    };
    if key == "review.enabled"
        && matches!(now.get("enabled"), Some(Value::Bool(false)))
        && !matches!(usual(key), Some(Value::Bool(false)))
    {
        return Ok(vec![if here {
            "Review is off for this project. The report and the final message say that no judge looked at it.".to_owned()
        } else {
            "Review is off for every project that does not turn it back on for itself. The report and the final message of each run say that no judge looked at it.".to_owned()
        }]);
    }
    if key == "review.grind" && truthy(now.get("grind")) {
        let stops = format!(
            "until a judge says it is ready to ship, until {GRIND_STALL} ship tests in a row bring nothing better, or until {GRIND_LIMIT} rounds are held. That can take hours"
        );
        return Ok(vec![if here {
            format!("This project keeps judging past its usual rounds {stops}.")
        } else {
            format!(
                "Every project that does not set its own keeps judging past its usual rounds {stops}."
            )
        }]);
    }
    let rounds = usual("review.rounds").unwrap_or(Value::Null);
    let now_rounds = now.get("rounds").cloned().unwrap_or(Value::Null);
    if key == "review.rounds"
        && now_rounds
            .as_f64()
            .is_some_and(|now| rounds.as_f64().is_some_and(|usual| now < usual))
    {
        let usual = super::number_text(&rounds);
        return Ok(vec![if here {
            format!(
                "This project asks for fewer judge rounds than the usual {usual}. The report and the final message say so."
            )
        } else {
            format!(
                "Every project that does not set its own asks for fewer judge rounds than the usual {usual}. The report and the final message of each run say so."
            )
        }]);
    }
    Ok(Vec::new())
}

fn setting_number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}

fn number_at(value: f64) -> String {
    super::number_text(&Value::from(value))
}

fn plural_number(count: f64, word: &str) -> String {
    format!(
        "{} {word}{}",
        number_at(count),
        if count == 1.0 { "" } else { "s" }
    )
}

fn judge_words(review: &Value) -> String {
    let truthy = |value: Option<&Value>| match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
        _ => false,
    };
    if !truthy(review.get("enabled")) {
        return "Nobody. Review is off, so the report and the final message say that no judge looked at it."
            .to_owned();
    }
    let rounds_count = setting_number(review.get("rounds"));
    let rounds = if truthy(review.get("grind")) {
        format!(
            "{}, then more for as long as no judge says it is ready to ship.",
            plural_number(rounds_count, "round")
        )
    } else {
        format!(
            "Up to {} before it ships.",
            plural_number(rounds_count, "round")
        )
    };
    if truthy(review.get("command")) {
        return format!(
            "A command that runs on this machine{}. {rounds}",
            review
                .get("model")
                .and_then(Value::as_str)
                .filter(|model| !model.is_empty())
                .map(|model| format!(", model {model}"))
                .unwrap_or_default()
        );
    }
    if let Some(model) = review
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
    {
        return format!(
            "{model}{}. {rounds}",
            review
                .get("provider")
                .and_then(Value::as_str)
                .filter(|provider| !provider.is_empty())
                .map(|provider| format!(" through {provider}"))
                .unwrap_or_default()
        );
    }
    format!(
        "Not chosen yet. Call 100x-setup to pick one. Until then the run asks the agent to pick a model from another vendor, or marks the project UNREVIEWED. {rounds}"
    )
}

fn plain_summary(loaded: &super::Loaded) -> String {
    let effective = &loaded.effective;
    let review = effective.get("review").cloned().unwrap_or(Value::Null);
    let builder = effective.get("builder").cloned().unwrap_or(Value::Null);
    let polish = effective.get("polish").cloned().unwrap_or(Value::Null);
    let subagents = effective.get("subagents").cloned().unwrap_or(Value::Null);
    let morning = effective.get("morning").cloned().unwrap_or(Value::Null);
    let budget = effective.get("budget").cloned().unwrap_or(Value::Null);
    let passes = setting_number(polish.get("passes"));
    let preset = preset_of(effective);
    let mut lines = vec![
        format!("Who judges. {}", judge_words(&review)),
        format!(
            "Who builds. {}",
            builder
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("The model of the thread you start it in.")
        ),
        format!(
            "Polish. {} after the build.{}",
            if passes == 1.0 {
                "1 pass".to_owned()
            } else {
                format!("{} passes", number_at(passes))
            },
            if preset == "lite" || preset == "medium" {
                format!(
                    " {} is on, so about {} judge calls a run. Tokens the thread itself uses are not counted.",
                    if preset == "lite" { "Lite" } else { "Medium" },
                    number_at(judge_calls(effective))
                )
            } else {
                String::new()
            }
        ),
        format!(
            "Helpers. At most {} at once.{}",
            number_at(setting_number(subagents.get("atOnce"))),
            match budget.get("tokens") {
                None | Some(Value::Null) => String::new(),
                Some(tokens) => format!(
                    " A run stops starting helpers at {} tokens.",
                    super::locale_number(setting_number(Some(tokens)))
                ),
            }
        ),
        format!(
            "Report page. The last {} of finished runs.",
            plural_number(setting_number(morning.get("windowHours")), "hour")
        ),
        format!(
            "Files. Yours is {}. This project's is {}.",
            loaded.files.global.display(),
            loaded
                .files
                .local
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "none, you are not inside a project with .100x".to_owned())
        ),
    ];
    if loaded
        .problems
        .iter()
        .any(|problem| problem.level == "error")
    {
        lines.push(
            "Problem. A settings file is wrong. `100x config validate` says where.".to_owned(),
        );
    }
    lines.push(String::new());
    lines.push(
        "Change one with `100x config set <path> <value> --global` (or --local). `100x config print` shows every setting as the tool reads it."
            .to_owned(),
    );
    lines.join("\n")
}

fn print_json(ctx: &mut Ctx<'_>, value: &Value) -> Result<(), Fail> {
    let body = serde_json::to_string_pretty(value).map_err(|error| Fail::new(error.to_string()))?;
    ctx.say(body);
    Ok(())
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let sub = argv.first().map(String::as_str).unwrap_or("summary");
    let rest = argv.get(1..).unwrap_or(&[]);
    let parsed = args::parse(
        rest,
        &[
            ("global", false),
            ("local", false),
            ("sources", false),
            ("model", true),
            ("provider", true),
            ("option", true),
            ("clear", false),
        ],
        true,
    )?;
    let loaded = load(&ctx.cwd, &ctx.global)?;

    match sub {
        "summary" => {
            ctx.say(plain_summary(&loaded));
        }
        "print" => {
            let body = if parsed.flag("sources") {
                json!({
                    "files": files_json(&loaded.files),
                    "global": loaded.global,
                    "local": loaded.local,
                    "effective": loaded.effective,
                })
            } else {
                loaded.effective.clone()
            };
            print_json(ctx, &body)?;
        }
        "get" => {
            let Some(key) = parsed.positionals.first() else {
                return Err(Fail::new("Usage: 100x config get <path>"));
            };
            let Some(value) = get_path(&loaded.effective, key) else {
                return Err(Fail::new(format!("{key} is not set.")));
            };
            match value {
                Value::String(text) => ctx.say(text),
                other => ctx.say(
                    serde_json::to_string(other).map_err(|error| Fail::new(error.to_string()))?,
                ),
            }
        }
        "set" => {
            let (Some(key), Some(value)) = (parsed.positionals.first(), parsed.positionals.get(1))
            else {
                return Err(Fail::new(
                    "Usage: 100x config set <path> <value> --global | --local",
                ));
            };
            if !is_known_path(key) {
                return Err(Fail::new(format!(
                    "{key} is not a known setting. Run `100x config print` to see them."
                )));
            }
            let scope = scope_of(&parsed)?;
            let coerced = super::coerce(value);
            let key = key.clone();
            let file = write_scope(scope, &ctx.cwd, &ctx.global, |object| {
                set_path(object, &key, coerced);
                Ok(())
            })?;
            let written = load(&ctx.cwd, &ctx.global)?;
            ctx.say(format!(
                "wrote {}\n{key} = {}",
                file.display(),
                json_line(get_path(&written.effective, &key))
            ));
            for note in review_notes(&key, scope, &ctx.cwd, &ctx.global)? {
                ctx.say(note);
            }
        }
        "unset" => {
            let Some(key) = parsed.positionals.first() else {
                return Err(Fail::new(
                    "Usage: 100x config unset <path> --global | --local",
                ));
            };
            let scope = scope_of(&parsed)?;
            let key = key.clone();
            let file = write_scope(scope, &ctx.cwd, &ctx.global, |object| {
                unset_path(object, &key);
                Ok(())
            })?;
            let written = load(&ctx.cwd, &ctx.global)?;
            ctx.say(format!(
                "wrote {}\n{key} = {}",
                file.display(),
                json_line(get_path(&written.effective, &key))
            ));
        }
        "role" => {
            let Some(role) = parsed.positionals.first() else {
                return Err(Fail::new(format!(
                    "Usage: 100x config role <{}> --model <id> ... --global | --local",
                    ROLES.join("|")
                )));
            };
            if !ROLES.contains(&role.as_str()) {
                return Err(Fail::new(format!(
                    "Usage: 100x config role <{}> --model <id> ... --global | --local",
                    ROLES.join("|")
                )));
            }
            let clear = parsed.flag("clear");
            let model = parsed.value("model");
            if clear == model.is_some_and(|model| !model.is_empty()) {
                return Err(Fail::new(
                    "Give --model <id>, or --clear to go back to the thread's own model.",
                ));
            }
            let scope = scope_of(&parsed)?;
            let lower = if scope == "global" {
                defaults()
            } else {
                merge(&defaults(), &loaded.global)
            };
            let options = parse_options(parsed.values("option"))?;
            let provider = parsed.value("provider");
            let role = role.clone();
            let file = write_scope(scope, &ctx.cwd, &ctx.global, |object| {
                apply_role(object, &role, provider, model, &options, clear, &lower)
            })?;
            let written = load(&ctx.cwd, &ctx.global)?.effective;
            let shown = if ["review", "fallback", "overnight"].contains(&role.as_str()) {
                match helper_target(&written, &role, &format!("{role} role")) {
                    Ok(value) => value
                        .as_ref()
                        .map(|value| serde_json::to_string(value).unwrap_or_default())
                        .unwrap_or_else(|| "null".to_owned()),
                    Err(error) => format!("not a target a helper may start on. {}", error.message),
                }
            } else {
                serde_json::to_string(&target_for(&written, &role))
                    .map_err(|error| Fail::new(error.to_string()))?
            };
            ctx.say(format!("wrote {}\n{role} = {shown}", file.display()));
        }
        "target" => {
            let Some(role) = parsed.positionals.first() else {
                return Err(Fail::new(format!(
                    "Usage: 100x config target <{}>",
                    ROLES.join("|")
                )));
            };
            if !ROLES.contains(&role.as_str()) {
                return Err(Fail::new(format!(
                    "Usage: 100x config target <{}>",
                    ROLES.join("|")
                )));
            }
            let value = if ["review", "fallback", "overnight"].contains(&role.as_str()) {
                match helper_target(&loaded.effective, role, &format!("{role} role"))? {
                    Some(value) => value,
                    None => Value::Null,
                }
            } else {
                target_for(&loaded.effective, role)
            };
            ctx.say(serde_json::to_string(&value).map_err(|error| Fail::new(error.to_string()))?);
        }
        "preset" => {
            let Some(name) = parsed.positionals.first() else {
                ctx.say(format!(
                    "Now. {}. About {} judge calls a run.\n\nlite. 1 polish pass, 2 judge rounds, 2 features built ahead. About 3 judge calls a run and not 8. For a small plan.\nmedium. 2 polish passes, 3 judge rounds, 3 features built ahead. About 5 judge calls a run and not 8. For a plan with some room.\nstandard. 3 polish passes, 5 judge rounds, 5 features built ahead. The usual.\n\nPick one with `100x config preset <lite|medium|standard> --global` (or --local).",
                    preset_of(&loaded.effective),
                    number_at(judge_calls(&loaded.effective))
                ));
                return Ok(0);
            };
            if PRESETS.get(name.as_str()).is_none() {
                let names: Vec<&str> = PRESETS
                    .as_object()
                    .map(|presets| presets.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                let (last, before) = names.split_last().expect("presets");
                return Err(Fail::new(format!(
                    "There is no preset \"{name}\". The presets are {} and {last}.",
                    before.join(", ")
                )));
            }
            let scope = scope_of(&parsed)?;
            let preset_name = name.clone();
            let file = write_scope(scope, &ctx.cwd, &ctx.global, |object| {
                for key in PRESET_KEYS {
                    match PRESETS
                        .get(preset_name.as_str())
                        .and_then(|preset| preset.get(key))
                    {
                        Some(value) => set_path(object, key, value.clone()),
                        None => unset_path(object, key),
                    }
                }
                Ok(())
            })?;
            let written = load(&ctx.cwd, &ctx.global)?.effective;
            let where_ = if scope == "global" {
                "for every project that does not set its own"
            } else {
                "for this project"
            };
            ctx.say(format!("wrote {}", file.display()));
            let passes = setting_number(
                written
                    .get("polish")
                    .and_then(|polish| polish.get("passes")),
            );
            let passes_text = format!(
                "{} polish pass{}",
                number_at(passes),
                if passes == 1.0 { "" } else { "es" }
            );
            let rounds = setting_number(
                written
                    .get("review")
                    .and_then(|review| review.get("rounds")),
            );
            let depth = setting_number(written.get("depth").and_then(|depth| depth.get("max")));
            if name.as_str() != "standard" {
                ctx.say(format!(
                    "{} is on {where_}. {passes_text}, {}, {} built ahead. About {} judge calls a run and not {}.",
                    if name == "lite" { "Lite" } else { "Medium" },
                    plural_number(rounds, "judge round"),
                    plural_number(depth, "feature"),
                    number_at(judge_calls(&written)),
                    number_at(judge_calls(&defaults()))
                ));
            } else {
                ctx.say(format!(
                    "The usual is back {where_}. {passes_text}, {}, {} built ahead.",
                    plural_number(rounds, "judge round"),
                    plural_number(depth, "feature")
                ));
            }
            if name.as_str() != "standard" {
                ctx.say("Your models, the judge in every loop and the careful test of the one thing that must not break stay as they were. The report and the final message say that a run took fewer passes and rounds than usual.");
            }
        }
        "path" => {
            ctx.say(format!(
                "global {}\nlocal  {}",
                loaded.files.global.display(),
                loaded
                    .files
                    .local
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "none (not inside a project with .100x)".to_owned())
            ));
        }
        "validate" => {
            if loaded.problems.is_empty() {
                ctx.say("config ok");
                return Ok(0);
            }
            for problem in &loaded.problems {
                ctx.say(format!(
                    "{} {} {}",
                    problem.level, problem.path, problem.message
                ));
            }
            return Ok(i32::from(
                loaded
                    .problems
                    .iter()
                    .any(|problem| problem.level == "error"),
            ));
        }
        other => {
            return Err(Fail::new(format!(
                "unknown config command \"{other}\". Run `100x help config`."
            )));
        }
    }
    Ok(0)
}
