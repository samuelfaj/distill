// Modified for Distill by Samuel Fajreldines, 2026.
//! Starting a run and saying where it stands (upstream `lib/init.mjs`, `lib/status.mjs`).

use std::fs;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use crate::project::prompt::{PROMPT_MARKER, PROMPT_MARKER_TEXT, project_template};
use crate::runlog::decisions;
use crate::{CmdResult, Ctx, Fail, args, git, paths};

pub mod status;

pub const INIT_USAGE: &str = "
100x init [dir] [--json] [--no-git] [--track] [--fresh]

Sets up <dir>/.100x (project.md, decisions.tsv, STATE.md, shots, must-not-break, review), keeps it out of git
through .git/info/exclude, runs git init when the folder has no repository, and detects the stack.
Safe to run again. It never overwrites a file. --track keeps .100x visible to git.
A folder can hold one run after another. When an earlier run is here, init says so. A new brief should start clean:
--fresh moves the earlier run's files (project.md, STATE.md, run.json, shots, loops, clock and the rest) into
.100x/archive/<time>, moves its stage tags (100x/core and the rest) to 100x/archive/<time>/, and keeps decisions.tsv and config.json. To pick the earlier run up instead, do not run init.
";

const FRAMEWORKS: &[(&str, Option<u16>)] = &[
    ("next", Some(3000)),
    ("vite", Some(5173)),
    ("astro", Some(4321)),
    ("@sveltejs/kit", Some(5173)),
    ("nuxt", Some(3000)),
    ("react-scripts", Some(3000)),
    ("expo", Some(8081)),
    ("express", Some(3000)),
    ("fastify", Some(3000)),
    ("hono", Some(3000)),
    ("phaser", None),
    ("pixi.js", None),
    ("three", None),
    ("electron", None),
    ("react-native", None),
];

const DEPLOY_FILES: &[(&str, &str)] = &[
    ("vercel.json", "vercel"),
    (".vercel", "vercel"),
    ("netlify.toml", "netlify"),
    ("wrangler.toml", "cloudflare"),
    ("wrangler.jsonc", "cloudflare"),
    ("firebase.json", "firebase"),
    ("fly.toml", "fly"),
];

const STATE_TEMPLATE: &str = "# State

Stage: 0 Open
Next: write the prompt in project.md (references/prompt.md), check it with `100x prompt check`, then send the short first message
Open risks: none yet

To continue: read project.md, decisions.tsv and this file, then `git log --oneline -10`.
";

fn read_text(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolved(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&base.join(path))
    }
}

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// The stack in this folder: what runs it, and where it is served.
pub fn detect(root: &Path) -> Value {
    let exists = |file: &str| root.join(file).exists();
    let read = |file: &str| read_text(&root.join(file));
    let mut out = Map::new();
    out.insert("kind".to_owned(), Value::String("unknown".to_owned()));
    out.insert("packageManager".to_owned(), Value::Null);
    out.insert("scripts".to_owned(), json!({}));
    out.insert("frameworks".to_owned(), json!([]));
    out.insert("devCommand".to_owned(), Value::Null);
    out.insert("urlGuess".to_owned(), Value::Null);
    out.insert("deployHints".to_owned(), json!([]));
    out.insert("playwright".to_owned(), Value::Bool(false));

    let package_text = read("package.json").filter(|text| !text.is_empty());
    if let Some(text) = package_text {
        let package = serde_json::from_str::<Value>(&text)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let mut deps = Map::new();
        for section in ["dependencies", "devDependencies"] {
            if let Some(entries) = object(package.get(section)) {
                for (name, value) in entries {
                    deps.insert(name.clone(), value.clone());
                }
            }
        }
        out.insert("kind".to_owned(), Value::String("node".to_owned()));
        let manager = if exists("pnpm-lock.yaml") {
            "pnpm"
        } else if exists("yarn.lock") {
            "yarn"
        } else if exists("bun.lock") || exists("bun.lockb") {
            "bun"
        } else {
            "npm"
        };
        out.insert(
            "packageManager".to_owned(),
            Value::String(manager.to_owned()),
        );
        let mut scripts = Map::new();
        if let Some(entries) = object(package.get("scripts")) {
            for key in ["dev", "start", "build", "test", "preview"] {
                if let Some(value) = entries.get(key).filter(|value| is_truthy(value)) {
                    scripts.insert(key.to_owned(), value.clone());
                }
            }
        }
        out.insert("scripts".to_owned(), Value::Object(scripts));
        let mut names = Vec::new();
        let mut url: Option<String> = None;
        for (name, port) in FRAMEWORKS {
            if !deps.get(*name).is_some_and(is_truthy) {
                continue;
            }
            names.push(Value::String((*name).to_owned()));
            if let Some(port) = port
                && url.is_none()
            {
                url = Some(format!("http://localhost:{port}"));
            }
        }
        out.insert("frameworks".to_owned(), Value::Array(names));
        let scripts = out
            .get("scripts")
            .and_then(Value::as_object)
            .expect("scripts");
        let script = if scripts.contains_key("dev") {
            Some("dev")
        } else if scripts.contains_key("start") {
            Some("start")
        } else {
            None
        };
        if let Some(script) = script {
            out.insert(
                "devCommand".to_owned(),
                Value::String(format!("{manager} run {script}")),
            );
        }
        out.insert(
            "urlGuess".to_owned(),
            url.map_or(Value::Null, Value::String),
        );
        out.insert(
            "playwright".to_owned(),
            Value::Bool(
                deps.get("playwright").is_some_and(is_truthy)
                    || deps.get("@playwright/test").is_some_and(is_truthy),
            ),
        );
    } else if exists("pyproject.toml") || exists("requirements.txt") {
        out.insert("kind".to_owned(), Value::String("python".to_owned()));
    } else if exists("index.html") {
        out.insert("kind".to_owned(), Value::String("static".to_owned()));
        out.insert(
            "devCommand".to_owned(),
            Value::String("python3 -m http.server 8000".to_owned()),
        );
        out.insert(
            "urlGuess".to_owned(),
            Value::String("http://localhost:8000".to_owned()),
        );
    }
    let mut hints: Vec<Value> = Vec::new();
    for (file, name) in DEPLOY_FILES {
        if exists(file) && !hints.iter().any(|hint| hint.as_str() == Some(name)) {
            hints.push(Value::String((*name).to_owned()));
        }
    }
    out.insert("deployHints".to_owned(), Value::Array(hints));
    Value::Object(out)
}

// What one run leaves in .100x. A new brief in the same folder starts without any of it. The decisions log stays, because
// its start rows already mark where each run began, and so does config.json.
const RUN_FILES: &[&str] = &[
    "project.md",
    PROMPT_MARKER,
    "STATE.md",
    "run.json",
    "finished.json",
    "REPORT.md",
    "REPORT.html",
    "clock.json",
    "watchdog.json",
];
// audit is there for runs made before 100x dropped the page audit, so an old run is still put aside whole.
const RUN_FOLDERS: &[&str] = &[
    "shots",
    "audit",
    "review",
    "loops",
    "must-not-break",
    "solo",
];

fn read_state(root: &Path, name: &str) -> String {
    read_text(&project_file(root, name)).unwrap_or_default()
}

fn project_file(root: &Path, name: &str) -> PathBuf {
    root.join(paths::PROJECT_DIR).join(name)
}

// A run is here when it logged its start, wrote run.json, or moved STATE.md past "0 Open".
fn earlier_run(root: &Path) -> Option<Map<String, Value>> {
    let state = read_state(root, "STATE.md");
    let stage = regex::Regex::new(r"(?im)^Stage:[ \t]*(.+)$")
        .expect("valid stage regex")
        .captures(&state)
        .and_then(|hit| hit.get(1))
        .map(|hit| hit.as_str().trim().to_owned());
    let start = regex::Regex::new(r"^0\b").expect("valid stage start");
    let began = decisions::read_rows(&project_file(root, "decisions.tsv"))
        .iter()
        .any(decisions::is_run_start)
        || !read_state(root, "run.json").is_empty()
        || stage
            .as_deref()
            .is_some_and(|stage| !stage.is_empty() && !start.is_match(stage));
    if !began {
        return None;
    }
    let watchdog = read_text(&project_file(root, "watchdog.json"))
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("scheduledTaskId").cloned())
        .unwrap_or(Value::Null);
    let mut out = Map::new();
    out.insert(
        "finished".to_owned(),
        Value::Bool(project_file(root, "finished.json").exists()),
    );
    out.insert("stage".to_owned(), stage.map_or(Value::Null, Value::String));
    out.insert("watchdog".to_owned(), watchdog);
    Some(out)
}

fn stage_tags(root: &Path) -> Vec<String> {
    git::lines(root, &["tag", "-l", "100x/*"])
        .into_iter()
        .filter(|tag| !tag.starts_with("100x/archive/"))
        .collect()
}

// Moves the tags of the run that is being put aside to 100x/archive/<stamp>/<name>. The commits they name do not move.
fn archive_stage_tags(root: &Path, stamp: &str) -> Vec<String> {
    let mut moved = Vec::new();
    for tag in stage_tags(root) {
        let name = tag.strip_prefix("100x/").unwrap_or(&tag);
        let to = format!("refs/tags/100x/archive/{stamp}/{name}");
        let from = format!("refs/tags/{tag}");
        if git::git(root, &["update-ref", &to, &from]).is_none() {
            continue;
        }
        git::git(root, &["update-ref", "-d", &from]);
        moved.push(tag);
    }
    moved
}

fn archive_earlier_run(
    root: &Path,
    now: DateTime<Utc>,
) -> Result<Option<Map<String, Value>>, Fail> {
    let state = root.join(paths::PROJECT_DIR);
    let mut hero: Vec<String> = fs::read_dir(&state)?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| name.starts_with("hero."))
        .collect();
    hero.sort();
    let names: Vec<String> = RUN_FILES
        .iter()
        .chain(RUN_FOLDERS.iter())
        .map(|name| (*name).to_owned())
        .chain(hero)
        .filter(|name| state.join(name).exists())
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let mut target = state.join("archive").join(&stamp);
    let mut n = 2;
    while target.exists() {
        target = state.join("archive").join(format!("{stamp}-{n}"));
        n += 1;
    }
    fs::create_dir_all(&target)?;
    for name in &names {
        fs::rename(state.join(name), target.join(name))?;
    }
    let tag_stamp = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or(stamp);
    let tags = archive_stage_tags(root, &tag_stamp);
    let mut out = Map::new();
    out.insert(
        "dir".to_owned(),
        Value::String(paths::relative(root, &target)),
    );
    out.insert(
        "tags".to_owned(),
        Value::Array(tags.into_iter().map(Value::String).collect()),
    );
    Ok(Some(out))
}

/// Sets up `.100x` in `dir` (or `cwd`), and returns what it found.
pub fn init_project(
    cwd: &Path,
    global: &Path,
    dir: Option<&Path>,
    use_git: bool,
    track: bool,
    fresh: bool,
    now: DateTime<Utc>,
) -> Result<Value, Fail> {
    let root = resolved(cwd, dir.unwrap_or(Path::new(".")));
    if !root.exists() {
        return Err(Fail::new(format!("{} does not exist.", root.display())));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let is_home = home.as_deref() == Some(root.as_path());
    let is_root = root.parent().is_none();
    if is_home || is_root || root.join(paths::PROJECT_DIR) == global {
        return Err(Fail::new(format!(
            "Refusing to set up a project in {}. Run this inside the project folder.",
            root.display()
        )));
    }

    let mut earlier = earlier_run(&root);
    let had_earlier = earlier.is_some();
    if let Some(earlier) = earlier.as_mut()
        && fresh
    {
        let moved = archive_earlier_run(&root, now)?;
        earlier.insert(
            "archivedTo".to_owned(),
            moved
                .as_ref()
                .and_then(|moved| moved.get("dir").cloned())
                .unwrap_or(Value::Null),
        );
        let tags = moved
            .as_ref()
            .and_then(|moved| moved.get("tags"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !tags.is_empty() {
            earlier.insert("archivedTags".to_owned(), Value::Array(tags));
        }
    }

    let mut created: Vec<Value> = Vec::new();
    let ensure_dir = |rel: &str, created: &mut Vec<Value>| -> Result<(), Fail> {
        let abs = root.join(rel);
        if !abs.exists() {
            fs::create_dir_all(&abs)?;
            created.push(Value::String(rel.to_owned()));
        }
        Ok(())
    };
    let ensure_file = |rel: &str, content: &str, created: &mut Vec<Value>| -> Result<(), Fail> {
        let abs = root.join(rel);
        if !abs.exists() {
            fs::write(&abs, content)?;
            created.push(Value::String(rel.to_owned()));
        }
        Ok(())
    };
    for sub in ["", "shots", "must-not-break", "review"] {
        let rel = if sub.is_empty() {
            paths::PROJECT_DIR.to_owned()
        } else {
            format!("{}/{sub}", paths::PROJECT_DIR)
        };
        ensure_dir(&rel, &mut created)?;
    }
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    ensure_file(
        &format!("{}/project.md", paths::PROJECT_DIR),
        &project_template(&name),
        &mut created,
    )?;
    if !had_earlier || fresh {
        ensure_file(
            &format!("{}/{PROMPT_MARKER}", paths::PROJECT_DIR),
            PROMPT_MARKER_TEXT,
            &mut created,
        )?;
    }
    ensure_file(
        &format!("{}/decisions.tsv", paths::PROJECT_DIR),
        &format!("{}\n", decisions::COLUMNS.join("\t")),
        &mut created,
    )?;
    ensure_file(
        &format!("{}/STATE.md", paths::PROJECT_DIR),
        STATE_TEMPLATE,
        &mut created,
    )?;

    let mut inside =
        git::git(&root, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
    if !inside && use_git {
        git::git(&root, &["init", "-q"]);
        inside =
            git::git(&root, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
        if inside {
            created.push(Value::String("git repository".to_owned()));
        }
    }
    let mut excluded = false;
    if inside
        && !track
        && let Some(exclude) = git::git(&root, &["rev-parse", "--git-path", "info/exclude"])
    {
        let file = resolved(&root, Path::new(&exclude));
        let text = read_text(&file).unwrap_or_default();
        if !text.split('\n').any(|line| line == ".100x/") {
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            let newline = if !text.is_empty() && !text.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            fs::write(&file, format!("{text}{newline}.100x/\n"))?;
        }
        excluded = true;
    }
    let status = if inside {
        git::git(&root, &["status", "--porcelain"])
    } else {
        None
    };
    let mut repo = Map::new();
    repo.insert("present".to_owned(), Value::Bool(inside));
    repo.insert(
        "branch".to_owned(),
        if inside {
            git::git(&root, &["symbolic-ref", "--short", "-q", "HEAD"])
                .map_or(Value::Null, Value::String)
        } else {
            Value::Null
        },
    );
    repo.insert(
        "head".to_owned(),
        if inside {
            git::git(&root, &["rev-parse", "--short", "HEAD"]).map_or(Value::Null, Value::String)
        } else {
            Value::Null
        },
    );
    repo.insert(
        "clean".to_owned(),
        if inside {
            Value::Bool(status.as_deref() == Some(""))
        } else {
            Value::Null
        },
    );
    repo.insert("ignoresStateFolder".to_owned(), Value::Bool(excluded));

    let mut out = Map::new();
    out.insert(
        "root".to_owned(),
        Value::String(root.to_string_lossy().into_owned()),
    );
    out.insert("created".to_owned(), Value::Array(created));
    out.insert(
        "earlier".to_owned(),
        earlier.map_or(Value::Null, Value::Object),
    );
    out.insert("git".to_owned(), Value::Object(repo));
    out.insert("stack".to_owned(), detect(&root));
    Ok(Value::Object(out))
}

pub fn run_init(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[
            ("json", false),
            ("no-git", false),
            ("track", false),
            ("fresh", false),
        ],
        true,
    )?;
    let dir = parsed.positionals.first().map(PathBuf::from);
    let result = init_project(
        &ctx.cwd,
        &ctx.global,
        dir.as_deref(),
        !parsed.flag("no-git"),
        parsed.flag("track"),
        parsed.flag("fresh"),
        Utc::now(),
    )?;
    if parsed.flag("json") {
        ctx.say(
            serde_json::to_string_pretty(&result).map_err(|error| Fail::new(error.to_string()))?,
        );
        return Ok(0);
    }
    let stack = result.get("stack").expect("stack");
    let repo = result.get("git").expect("git");
    let created: Vec<&str> = result
        .get("created")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let root = result.get("root").and_then(Value::as_str).unwrap_or("");
    ctx.say(format!("project   {root}"));
    ctx.say(format!(
        "created   {}",
        if created.is_empty() {
            "nothing, already set up".to_owned()
        } else {
            created.join(", ")
        }
    ));
    if let Some(earlier) = result.get("earlier").filter(|value| !value.is_null()) {
        let finished = earlier
            .get("finished")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let stage = earlier.get("stage").and_then(Value::as_str);
        let was = if finished {
            "finished".to_owned()
        } else {
            format!(
                "not finished{}",
                stage
                    .filter(|stage| !stage.is_empty())
                    .map_or(String::new(), |stage| format!(", {stage}"))
            )
        };
        let archived = earlier.get("archivedTo").and_then(Value::as_str);
        let tags = earlier
            .get("archivedTags")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let said = if let Some(to) = archived {
            let tags_said = if tags.is_empty() {
                String::new()
            } else if tags.len() == 1 {
                " Its tag is now under 100x/archive/, so this run can use the names again."
                    .to_owned()
            } else {
                format!(
                    " Its {} stage tags are now under 100x/archive/, so this run can use the names again.",
                    tags.len()
                )
            };
            format!(
                "earlier   moved the earlier run ({was}) to {to}. This run starts clean.{tags_said}"
            )
        } else {
            format!(
                "earlier   a run is already here ({was}). A new brief starts clean with 100x init --fresh. To pick it up, skip init and call 100x-continue."
            )
        };
        ctx.say(said);
        if let Some(watchdog) = earlier
            .get("watchdog")
            .and_then(|value| match value {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                Value::Number(number) => (number.as_f64() != Some(0.0)).then(|| number.to_string()),
                Value::Bool(true) => Some("true".to_owned()),
                _ => None,
            })
            .filter(|_| archived.is_some())
        {
            ctx.say(format!(
                "watchdog  the earlier run armed {watchdog}. Delete that scheduled task if it is still there."
            ));
        }
    }
    let present = repo
        .get("present")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if present {
        let branch = repo
            .get("branch")
            .and_then(Value::as_str)
            .unwrap_or("none yet");
        let head = repo
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or("no commits");
        let clean = repo.get("clean").and_then(Value::as_bool).unwrap_or(false);
        ctx.say(format!(
            "git       branch {branch}, head {head}, {}",
            if clean { "clean" } else { "has changes" }
        ));
    } else {
        ctx.say("git       no repository");
    }
    let kind = stack
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let manager = stack.get("packageManager").and_then(Value::as_str);
    let frameworks: Vec<&str> = stack
        .get("frameworks")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let stack_said = if kind == "unknown" {
        "not detected. Nothing in this folder names a stack, so it is set once the first version exists".to_owned()
    } else {
        format!(
            "{kind}{}{}",
            manager.map_or(String::new(), |manager| format!(" ({manager})")),
            if frameworks.is_empty() {
                String::new()
            } else {
                format!(", {}", frameworks.join(", "))
            }
        )
    };
    ctx.say(format!("stack     {stack_said}"));
    let dev = stack.get("devCommand").and_then(Value::as_str);
    let run_said = match dev {
        Some(dev) => format!(
            "{dev}{}",
            stack
                .get("urlGuess")
                .and_then(Value::as_str)
                .map_or(String::new(), |url| format!(" at {url}"))
        ),
        None => "not known yet. When the first version runs, set it with: 100x run set runCmd \"<command>\"".to_owned(),
    };
    ctx.say(format!("run       {run_said}"));
    let hints: Vec<&str> = stack
        .get("deployHints")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !hints.is_empty() {
        ctx.say(format!("deploy    {} config found", hints.join(", ")));
    }
    Ok(0)
}

pub use status::{STATUS_USAGE, run as run_status};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::run_in;

    fn git_with_config(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("git");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init(root: &Path, global: &Path, args: &[&str]) -> (i32, String, String) {
        let mut argv = vec!["init"];
        argv.extend_from_slice(args);
        run_in(root, global, &argv)
    }

    #[test]
    fn init_scaffolds_hides_the_state_folder_and_detects_the_stack() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"dev":"vite"},"dependencies":{"three":"1"},"devDependencies":{"vite":"5"}}"#,
        )
        .expect("package");
        std::fs::write(root.join("vercel.json"), "{}").expect("vercel");
        let (code, out, err) = init(&root, &global, &["--json"]);
        assert_eq!(code, 0, "{err}");
        let info: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(info["stack"]["kind"], json!("node"));
        assert_eq!(info["stack"]["devCommand"], json!("npm run dev"));
        assert_eq!(info["stack"]["urlGuess"], json!("http://localhost:5173"));
        let mut frameworks: Vec<String> = info["stack"]["frameworks"]
            .as_array()
            .expect("frameworks")
            .iter()
            .map(|value| value.as_str().unwrap_or("").to_owned())
            .collect();
        frameworks.sort();
        assert_eq!(frameworks, ["three", "vite"]);
        assert_eq!(info["stack"]["deployHints"], json!(["vercel"]));
        assert_eq!(info["git"]["present"], json!(true));
        for file in ["project.md", "decisions.tsv", "STATE.md"] {
            assert!(root.join(".100x").join(file).exists(), "{file}");
        }
        let status = git_with_config(&root, &["status", "--porcelain"]);
        assert!(!status.contains(".100x"), "{status}");
    }

    #[test]
    fn a_package_file_with_invalid_utf8_still_makes_the_stack_node() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::write(root.join("package.json"), b"{\"name\":\"a\"}\xFF").expect("package");
        assert_eq!(detect(root)["kind"], json!("node"));
    }

    #[test]
    fn the_project_file_has_a_place_for_the_pre_flight() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &["--no-git"]).0, 0);
        let text = std::fs::read_to_string(root.join(".100x/project.md")).expect("project.md");
        assert!(text.contains("\n## Pre-flight\n"));
    }

    #[test]
    fn init_refuses_the_global_folder_the_home_folder_and_the_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let global = home.join(".100x");
        let (code, _, err) = run_in(&home, &global, &["init", "--no-git"]);
        assert_ne!(code, 0);
        assert!(err.contains("Refusing"), "{err}");
        let (code, _, err) = run_in(Path::new("/"), &global, &["init", "--no-git"]);
        assert_ne!(code, 0);
        assert!(err.contains("Refusing"), "{err}");
    }

    #[test]
    fn init_is_safe_to_run_twice_and_never_overwrites() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &[]).0, 0);
        std::fs::write(root.join(".100x/project.md"), "my words").expect("write");
        let (code, out, err) = init(&root, &global, &["--json"]);
        assert_eq!(code, 0, "{err}");
        let again: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(again["created"], json!([]));
        assert_eq!(
            std::fs::read_to_string(root.join(".100x/project.md")).expect("read"),
            "my words"
        );
        let exclude = std::fs::read_to_string(root.join(".git/info/exclude")).expect("exclude");
        assert_eq!(
            exclude.split('\n').filter(|line| *line == ".100x/").count(),
            1
        );
    }

    #[test]
    fn a_plain_index_html_folder_is_detected_as_static() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        std::fs::write(root.join("index.html"), "<p>hi</p>").expect("html");
        let (code, out, _) = init(&root, &global, &["--json", "--no-git"]);
        assert_eq!(code, 0);
        let info: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(info["stack"]["kind"], json!("static"));
        assert_eq!(info["git"]["present"], json!(false));
        assert!(!root.join(".git").exists());
    }

    #[test]
    fn track_leaves_the_state_folder_visible() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &["--track"]).0, 0);
        let status = git_with_config(&root, &["status", "--porcelain", "-uall"]);
        assert!(status.contains(".100x/decisions.tsv"), "{status}");
    }

    fn earlier_run_in(root: &Path, global: &Path) {
        assert_eq!(init(root, global, &[]).0, 0);
        std::fs::write(
            root.join(".100x/STATE.md"),
            "Stage: 4 Polish\nNext: pass 2\n",
        )
        .expect("state");
        assert_eq!(run_in(root, global, &["log", "--start", "first-1"]).0, 0);
        assert_eq!(
            run_in(root, global, &["run", "set", "hero", "shots/x.png"]).0,
            0
        );
        assert_eq!(
            run_in(root, global, &["clock", "set", "+2h", "--fill"]).0,
            0
        );
        std::fs::create_dir_all(root.join(".100x/shots/pass-1")).expect("shots");
        std::fs::write(root.join(".100x/shots/pass-1/matrix.json"), "{}").expect("matrix");
        std::fs::create_dir_all(root.join(".100x/loops/pass-1")).expect("loops");
        std::fs::write(root.join(".100x/loops/pass-1/ask.md"), "ask").expect("ask");
    }

    #[test]
    fn init_names_an_earlier_run_and_leaves_its_files_alone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        earlier_run_in(&root, &global);
        let (code, out, err) = init(&root, &global, &["--json"]);
        assert_eq!(code, 0, "{err}");
        let info: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(
            info["earlier"],
            json!({ "finished": false, "stage": "4 Polish", "watchdog": null })
        );
        assert!(root.join(".100x/run.json").exists());
        let text = init(&root, &global, &[]).1;
        assert!(
            regex::Regex::new(r"earlier\s+a run is already here \(not finished, 4 Polish\)\. A new brief starts clean with 100x init --fresh\. To pick it up, skip init and call 100x-continue\.")
                .expect("pattern")
                .is_match(&text),
            "{text}"
        );
    }

    #[test]
    fn an_empty_stage_is_no_earlier_run_and_prints_no_comma() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(root.join(".100x")).expect("100x");
        std::fs::write(root.join(".100x/STATE.md"), "Stage:  \nNext: x\n").expect("state");
        assert!(
            earlier_run(&root).is_none(),
            "an empty stage does not begin a run"
        );

        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &[]).0, 0);
        std::fs::write(root.join(".100x/STATE.md"), "Stage:  \nNext: x\n").expect("state");
        std::fs::write(root.join(".100x/run.json"), "{}").expect("run");
        let info: Value = serde_json::from_str(&init(&root, &global, &["--json"]).1).expect("json");
        assert_eq!(info["earlier"]["stage"], Value::String(String::new()));
        let text = init(&root, &global, &[]).1;
        assert!(text.contains("(not finished)"), "{text}");
        assert!(!text.contains("not finished, "), "{text}");
    }

    #[test]
    fn fresh_names_a_numeric_watchdog_id() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        earlier_run_in(&root, &global);
        std::fs::write(
            root.join(".100x/watchdog.json"),
            r#"{"scheduledTaskId":42}"#,
        )
        .expect("watchdog");
        let (code, out, err) = init(&root, &global, &["--fresh"]);
        assert_eq!(code, 0, "{err}");
        assert!(
            out.contains(
                "watchdog  the earlier run armed 42. Delete that scheduled task if it is still there."
            ),
            "{out}"
        );
    }

    #[test]
    fn a_second_archive_in_the_same_second_keeps_the_suffix_on_the_tag_folder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &[]).0, 0);
        git_with_config(&root, &["commit", "--allow-empty", "-m", "first run"]);
        git_with_config(&root, &["tag", "100x/core"]);
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        std::fs::write(root.join(".100x/STATE.md"), "Stage: 1 First\n").expect("state");
        archive_earlier_run(&root, now)
            .expect("first archive")
            .expect("moved");
        std::fs::write(root.join(".100x/STATE.md"), "Stage: 1 First\n").expect("state");
        git_with_config(&root, &["tag", "100x/core"]);
        let second = archive_earlier_run(&root, now)
            .expect("second archive")
            .expect("moved");
        let dir = second["dir"].as_str().expect("dir");
        assert!(dir.ends_with("-2"), "{dir}");
        let tags: Vec<String> = git_with_config(&root, &["tag", "-l", "100x/*"])
            .lines()
            .map(str::to_owned)
            .collect();
        let expected = format!("{}/core", dir.replace(".100x/", "100x/"));
        assert!(tags.contains(&expected), "{tags:?}");
    }

    #[test]
    fn fresh_moves_one_run_aside_keeps_the_log_and_the_settings_and_starts_clean() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        earlier_run_in(&root, &global);
        std::fs::write(root.join(".100x/config.json"), r#"{"polish":{"passes":2}}"#)
            .expect("config");
        std::fs::write(root.join(".100x/backlog.md"), "my own notes").expect("notes");
        let (code, out, err) = init(&root, &global, &["--fresh", "--json"]);
        assert_eq!(code, 0, "{err}");
        let info: Value = serde_json::from_str(&out).expect("json");
        let archived = info["earlier"]["archivedTo"].as_str().expect("archived");
        assert!(
            regex::Regex::new(r"^\.100x/archive/\d{8}T\d{6}Z$")
                .expect("pattern")
                .is_match(archived),
            "{archived}"
        );
        let moved = root.join(archived);
        for name in [
            "run.json",
            "clock.json",
            "STATE.md",
            "shots/pass-1/matrix.json",
            "loops/pass-1/ask.md",
        ] {
            assert!(moved.join(name).exists(), "{name}");
        }
        assert!(!root.join(".100x/run.json").exists());
        assert!(!root.join(".100x/clock.json").exists());
        assert!(!root.join(".100x/loops").exists());
        let state = std::fs::read_to_string(root.join(".100x/STATE.md")).expect("state");
        assert!(state.contains("\nStage: 0 Open\n"), "{state}");
        assert_eq!(
            std::fs::read_dir(root.join(".100x/shots"))
                .expect("shots")
                .count(),
            0
        );
        let trail = std::fs::read_to_string(root.join(".100x/decisions.tsv")).expect("trail");
        assert!(trail.contains("first-1"));
        assert_eq!(
            std::fs::read_to_string(root.join(".100x/config.json")).expect("config"),
            r#"{"polish":{"passes":2}}"#
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".100x/backlog.md")).expect("notes"),
            "my own notes"
        );
    }

    #[test]
    fn fresh_in_a_folder_with_no_earlier_run_changes_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &[]).0, 0);
        let (code, out, _) = init(&root, &global, &["--fresh", "--json"]);
        assert_eq!(code, 0);
        let info: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(info["earlier"], Value::Null);
        assert!(!root.join(".100x/archive").exists());
    }

    #[test]
    fn fresh_moves_the_stage_tags_aside_and_the_report_can_use_the_names_again() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        earlier_run_in(&root, &global);
        git_with_config(&root, &["commit", "--allow-empty", "-m", "first run"]);
        git_with_config(&root, &["tag", "100x/core"]);
        git_with_config(&root, &["tag", "-a", "-m", "polish", "100x/polish-1"]);
        let (code, out, err) = init(&root, &global, &["--fresh", "--json"]);
        assert_eq!(code, 0, "{err}");
        let info: Value = serde_json::from_str(&out).expect("json");
        let mut tags: Vec<String> = info["earlier"]["archivedTags"]
            .as_array()
            .expect("tags")
            .iter()
            .map(|tag| tag.as_str().unwrap_or("").to_owned())
            .collect();
        tags.sort();
        assert_eq!(tags, ["100x/core", "100x/polish-1"]);
        let stamp = Path::new(info["earlier"]["archivedTo"].as_str().expect("archived"))
            .file_name()
            .expect("stamp")
            .to_string_lossy()
            .into_owned();
        let mut listed: Vec<String> = git_with_config(&root, &["tag", "-l", "100x/*"])
            .lines()
            .map(str::to_owned)
            .collect();
        listed.sort();
        assert_eq!(
            listed,
            [
                format!("100x/archive/{stamp}/core"),
                format!("100x/archive/{stamp}/polish-1")
            ]
        );
        assert_eq!(
            git_with_config(
                &root,
                &[
                    "rev-parse",
                    &format!("100x/archive/{stamp}/core^{{commit}}")
                ]
            ),
            git_with_config(&root, &["rev-parse", "HEAD"]),
            "the tag still names the commit it did"
        );
        assert_eq!(
            git_with_config(
                &root,
                &["cat-file", "-t", &format!("100x/archive/{stamp}/polish-1")]
            ),
            "tag",
            "an annotated tag keeps its message"
        );
    }

    #[test]
    fn fresh_says_where_the_stage_tags_went_and_says_nothing_when_there_were_none() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        earlier_run_in(&root, &global);
        git_with_config(&root, &["commit", "--allow-empty", "-m", "first run"]);
        git_with_config(&root, &["tag", "100x/core"]);
        let said = init(&root, &global, &["--fresh"]).1;
        assert!(
            regex::Regex::new(r"earlier\s+moved the earlier run \(not finished, 4 Polish\) to \.100x/archive/\d{8}T\d{6}Z\. This run starts clean\. Its tag is now under 100x/archive/, so this run can use the names again\.")
                .expect("pattern")
                .is_match(&said),
            "{said}"
        );
        let none = temp.path().join("none");
        std::fs::create_dir_all(&none).expect("project");
        let none_global = temp.path().join("none-global");
        earlier_run_in(&none, &none_global);
        assert!(!init(&none, &none_global, &["--fresh"]).1.contains("tag"));
    }

    #[test]
    fn a_run_that_started_before_the_prompt_step_is_not_stamped_again_and_a_new_one_is() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        assert_eq!(init(&root, &global, &[]).0, 0);
        let marker = root.join(".100x/prompt-step");
        std::fs::remove_file(&marker).expect("marker");
        std::fs::write(
            root.join(".100x/STATE.md"),
            "# State\n\nStage: 3 Depth\nNext: pass 2\n",
        )
        .expect("state");
        assert_eq!(init(&root, &global, &["--no-git"]).0, 0);
        assert!(!marker.exists(), "a stage past 0 says the run began");

        let fresh = temp.path().join("fresh");
        std::fs::create_dir_all(&fresh).expect("project");
        assert_eq!(init(&fresh, &global, &[]).0, 0);
        std::fs::remove_file(fresh.join(".100x/prompt-step")).expect("marker");
        std::fs::write(
            fresh.join(".100x/STATE.md"),
            "# State\n\nStage: 0 Open (prompt written)\nNext: core\n",
        )
        .expect("state");
        assert_eq!(init(&fresh, &global, &["--no-git"]).0, 0);
        assert!(fresh.join(".100x/prompt-step").exists());

        let blank = temp.path().join("blank");
        std::fs::create_dir_all(&blank).expect("project");
        assert_eq!(init(&blank, &global, &[]).0, 0);
        std::fs::remove_file(blank.join(".100x/prompt-step")).expect("marker");
        std::fs::write(
            blank.join(".100x/STATE.md"),
            "# State\n\nStage:\nNext: write the prompt\n",
        )
        .expect("state");
        assert_eq!(init(&blank, &global, &["--no-git"]).0, 0);
        assert!(blank.join(".100x/prompt-step").exists());
    }

    #[test]
    fn a_write_that_fails_is_reported_instead_of_listed_as_created() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        std::fs::write(root.join(".100x"), "in the way").expect("file");
        let global = temp.path().join("global");
        let (code, _, err) = init(&root, &global, &["--no-git"]);
        assert_eq!(code, 1, "{err}");
        assert!(!err.is_empty());
    }

    #[test]
    fn a_fresh_archive_that_cannot_move_a_file_is_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(root.join(".100x")).expect("project");
        std::fs::write(root.join(".100x/run.json"), "{}").expect("run");
        std::fs::write(root.join(".100x/archive"), "in the way").expect("archive");
        let global = temp.path().join("global");
        let (code, _, err) = init(&root, &global, &["--no-git", "--fresh"]);
        assert_eq!(code, 1, "{err}");
    }

    #[test]
    fn the_stack_prints_the_way_the_command_says_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).expect("project");
        let global = temp.path().join("global");
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"5"}}"#,
        )
        .expect("package");
        let text = init(&root, &global, &["--no-git"]).1;
        assert!(text.contains("stack     node (npm), vite\n"), "{text}");
        assert!(
            text.contains("run       npm run dev at http://localhost:5173\n"),
            "{text}"
        );
        let empty = temp.path().join("empty");
        std::fs::create_dir_all(&empty).expect("project");
        let said = init(&empty, &global, &["--no-git"]).1;
        assert!(said.contains("stack     not detected."), "{said}");
        assert!(
            said.contains("run       not known yet. When the first version runs"),
            "{said}"
        );
    }
}
