// Modified for Distill by Samuel Fajreldines, 2026.
//! The blind half of a bake-off: tasks, the sealed key, the leak scan and the
//! folders a judge is pointed at (upstream `lib/eval/blind.mjs`).

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::Fail;

use super::receipt::{read_receipt, receipt_params};

pub const ORDERS: [&str; 2] = ["o1", "o2"];
pub const MODEL_SOURCES: [&str; 3] = ["sdk", "app", "self"];
pub const DEFAULT_ARMS: [&str; 2] = ["skill-off", "skill-on"];
pub const SEALED_LENGTH: usize = 16;
pub const VIEWPORTS: [(&str, u32, u32, f64); 2] =
    [("phone", 390, 844, 2.0), ("desktop", 1280, 800, 1.0)];

const SKIP_DIRS: [&str; 4] = [".git", ".100x", "node_modules", ".DS_Store"];
const SKIP_FILES: [&str; 5] = ["RUN.md", "STATE.md", "TASK.md", "MOCKUP.md", ".DS_Store"];
const MAX_SCAN_BYTES: u64 = 25 * 1024 * 1024;
const SNIFF_BYTES: usize = 8192;
const SHORT_WORD: usize = 6;

const BLUR: &str = "<style>html{filter:blur(6px)!important}</style>";
const BLANK_PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Empty</title><body style=\"margin:0;min-height:100vh;display:grid;place-items:center;font:16px system-ui,sans-serif;color:#666\">This page is empty.</body>\n";

pub struct Paths {
    pub config: PathBuf,
    pub runs: PathBuf,
    pub key: PathBuf,
    pub seal: PathBuf,
    pub leak: PathBuf,
    pub receipts: PathBuf,
    pub judge: PathBuf,
    pub arms: PathBuf,
    pub tasks: PathBuf,
}

pub fn paths(dir: &Path) -> Paths {
    Paths {
        config: dir.join("bakeoff.json"),
        runs: dir.join("runs.json"),
        key: dir.join("key.json"),
        seal: dir.join("key.sha256"),
        leak: dir.join("leakscan.json"),
        receipts: dir.join("receipts"),
        judge: dir.join("judge"),
        arms: dir.join("arms"),
        tasks: dir.join("tasks"),
    }
}

pub fn read_json(file: &Path, what: &str) -> Result<Value, Fail> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Fail::new(format!(
                "Could not read {what} at {}: it is not there",
                file.display()
            )));
        }
        Err(error) => {
            return Err(Fail::new(format!(
                "Could not read {what} at {}: {error}",
                file.display()
            )));
        }
    };
    serde_json::from_str(&text).map_err(|error| {
        Fail::new(format!(
            "Could not read {what} at {}: {error}",
            file.display()
        ))
    })
}

pub fn write_json(file: &Path, value: &Value) -> Result<(), Fail> {
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(value).map_err(|error| Fail::new(error.to_string()))?
    );
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(file, text)?;
    Ok(())
}

pub fn load_config(dir: &Path) -> Result<Value, Fail> {
    read_json(
        &paths(dir).config,
        "the bake-off setup (run 100x eval bakeoff init first)",
    )
}

/// mulberry32, so a seed fixes every draw and a reviewer can redraw it.
pub struct Rng {
    state: u32,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed as u32 }
    }

    pub fn next_f64(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x6d2b79f5);
        let mut t = self.state;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }
}

fn shuffle<T: Clone>(list: &[T], next: &mut Rng) -> Vec<T> {
    let mut copy = list.to_vec();
    for index in (1..copy.len()).rev() {
        let j = (next.next_f64() * (index + 1) as f64).floor() as usize;
        copy.swap(index, j);
    }
    copy
}

pub fn arm_folder(dir: &Path, arms: &[String], brief: &str, arm: &str) -> PathBuf {
    let at = arms.iter().position(|name| name == arm).unwrap_or(0);
    paths(dir).arms.join(brief).join(format!("arm-{}", at + 1))
}

fn task_text(brief: &str, folder: &Path, minutes: u64) -> String {
    format!(
        "# Task\n\n{}\n\n## Deliver\nMake a web prototype in this folder, {}. The entry file is index.html. It has no build step, needs no network and no installed package, and works when index.html is opened as a file. Everything it needs is in this folder.\nYou have {} minutes. Stop when they are up and leave the folder as it is. Do not touch any other folder.\nUse no skill from your list of installed skills, and open no SKILL.md file except one that a Method section below names.\nThe page stands as a finished product. Do not write the words \"unreviewed\" or \"mockup\" in any file in this folder, and put no label on it about how it was made. If a Method section asks you to mark the work, say so in your final message and in no file here.\nWrite RUN.md in this folder with one line that says how to open it.\n",
        brief.trim(),
        folder.display(),
        minutes
    )
}

pub struct InitOptions<'a> {
    pub briefs: &'a [Value],
    pub arms: Vec<String>,
    pub seed: Option<u64>,
    pub notes: &'a [(String, String)],
    pub minutes: u64,
    pub pin: bool,
}

pub struct Pinned {
    pub hash: String,
    pub version: String,
}

pub struct Init {
    pub seed: u64,
    pub order: Vec<String>,
    pub pinned: Option<Pinned>,
    pub tasks: Vec<PathBuf>,
}

fn valid_id(id: &str) -> bool {
    id.chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn method_text(global: &Path, pin: &Pinned) -> String {
    format!(
        "Follow the skill in {}. Its 100x command is 100x. It is the pinned build {}, Distill {}. Read no other SKILL.md file and use no other skill.",
        global.join("skills/100x-mockup/SKILL.md").display(),
        pin.hash,
        pin.version
    )
}

pub fn init_bakeoff(dir: &Path, global: &Path, options: InitOptions<'_>) -> Result<Init, Fail> {
    let briefs = options.briefs;
    if briefs.is_empty() {
        return Err(Fail::new(
            "The briefs file must hold a list of briefs, each with id, title and text.",
        ));
    }
    let mut ids = std::collections::HashSet::new();
    for brief in briefs {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        let title = brief.get("title").and_then(Value::as_str).unwrap_or("");
        let text = brief.get("text").and_then(Value::as_str).unwrap_or("");
        if !valid_id(id) || title.is_empty() || text.is_empty() {
            let shown = serde_json::to_string(brief).unwrap_or_default();
            return Err(Fail::new(format!(
                "A brief needs an id of lowercase letters, digits and hyphens, a title and a text. Got {}.",
                take_chars(&shown, 80)
            )));
        }
        if !ids.insert(id.to_owned()) {
            return Err(Fail::new(format!("Brief id {id} appears twice.")));
        }
    }
    let arms = options.arms;
    if arms.len() != 2 || arms[0] == arms[1] || !valid_id(&arms[0]) || !valid_id(&arms[1]) {
        return Err(Fail::new(format!(
            "A bake-off compares exactly two arms, named with lowercase letters, digits and hyphens. Got {}.",
            serde_json::to_string(&arms).unwrap_or_default()
        )));
    }
    if options.minutes < 1 {
        return Err(Fail::new("--minutes takes a whole number above 0."));
    }
    for (arm, _) in options.notes {
        if !arms.contains(arm) {
            return Err(Fail::new(format!(
                "--note names {arm}, which is not one of the arms. The arms are {} and {}. A method paragraph for an arm that does not exist would be dropped and the arm would run with none.",
                arms[0], arms[1]
            )));
        }
    }
    let where_ = paths(dir);
    if dir.exists() && !dir.is_dir() {
        return Err(Fail::new(format!(
            "{} is a file, not a folder. Name a folder for the bake-off.",
            dir.display()
        )));
    }
    if where_.config.exists() {
        return Err(Fail::new(format!(
            "{} already holds a bake-off. Use a new folder.",
            dir.display()
        )));
    }
    let drawn = options
        .seed
        .unwrap_or_else(|| u64::from(rand::random::<u32>() % (2u32.pow(31) - 1)) + 1);
    fs::create_dir_all(&where_.tasks)?;
    let pinned = options.pin.then(|| Pinned {
        hash: crate::embedded::content_hash(),
        version: crate::embedded::UPSTREAM_VERSION.to_owned(),
    });
    let mut methods: HashMap<String, String> = HashMap::new();
    if let Some(pin) = &pinned {
        methods.insert(arms[1].clone(), method_text(global, pin));
    }
    for (arm, text) in options.notes {
        methods.insert(arm.clone(), text.clone());
    }
    let mut tasks = Vec::new();
    for brief in briefs {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        let text = brief.get("text").and_then(Value::as_str).unwrap_or("");
        for arm in &arms {
            let folder = arm_folder(dir, &arms, id, arm);
            fs::create_dir_all(&folder)?;
            let task_file = where_.tasks.join(format!("{id}--{arm}.md"));
            let method = methods
                .get(arm)
                .filter(|text| !text.is_empty())
                .map(|text| format!("\n## Method\n{}\n", text.trim()))
                .unwrap_or_default();
            fs::write(
                &task_file,
                format!("{}{method}", task_text(text, &folder, options.minutes)),
            )?;
            tasks.push(task_file);
        }
    }
    let mut keys = Vec::new();
    for brief in briefs {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        for arm in &arms {
            keys.push(format!("{id}/{arm}"));
        }
    }
    let order = shuffle(&keys, &mut Rng::new(drawn ^ 0x5bd1e995));
    let protocol = crate::eval::protocol_hash();
    let mut config = Map::new();
    config.insert("version".to_owned(), json!(1));
    config.insert("protocol".to_owned(), json!(protocol));
    config.insert("arms".to_owned(), json!(arms));
    config.insert("briefs".to_owned(), Value::Array(briefs.to_vec()));
    config.insert("seed".to_owned(), json!(drawn));
    config.insert("minutes".to_owned(), json!(options.minutes));
    config.insert("order".to_owned(), json!(order));
    if let Some(pin) = &pinned {
        config.insert(
            "pinned".to_owned(),
            json!({ "hash": pin.hash, "version": pin.version }),
        );
    }
    config.insert(
        "createdAt".to_owned(),
        json!(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
    );
    write_json(&where_.config, &Value::Object(config))?;
    Ok(Init {
        seed: drawn,
        order,
        pinned,
        tasks,
    })
}

/// A pinned skill this build no longer embeds: the arms did not run the skill
/// the score measures.
pub fn pinned_mismatch(config: &Value) -> Option<String> {
    let pinned = config.get("pinned")?;
    let hash = pinned.get("hash").and_then(Value::as_str)?;
    let now = crate::embedded::content_hash();
    (hash != now).then(|| {
        format!(
            "the skill was pinned at {hash} and this build embeds {now}, so the arms did not run the skill this build measures"
        )
    })
}

pub fn judge_folders(dir: &Path) -> Vec<String> {
    let file = paths(dir).key;
    if !file.exists() {
        return Vec::new();
    }
    let Ok(key) = read_json(&file, "the key") else {
        return Vec::new();
    };
    let Some(items) = key.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .flat_map(|item| {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            ORDERS.map(|order| format!("{id}-{order}"))
        })
        .collect()
}

pub struct MarkOptions<'a> {
    pub key: Option<&'a str>,
    pub action: Option<&'a str>,
    pub model: Option<&'a str>,
    pub ran: Option<&'a str>,
    pub source: Option<&'a str>,
    pub tokens: Option<u64>,
    pub receipt: Option<&'a Path>,
    pub now: DateTime<Utc>,
}

pub fn mark_run(dir: &Path, global: &Path, options: MarkOptions<'_>) -> Result<Value, Fail> {
    let config = load_config(dir)?;
    let where_ = paths(dir);
    let mut valid = vec!["judge".to_owned()];
    valid.extend(
        judge_folders(dir)
            .into_iter()
            .map(|folder| format!("judge/{folder}")),
    );
    for brief in config
        .get("briefs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        for arm in config
            .get("arms")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            valid.push(format!("{id}/{}", arm.as_str().unwrap_or("")));
        }
    }
    let key = options.key.unwrap_or("");
    if !valid.iter().any(|name| name == key) {
        return Err(Fail::new(format!(
            "{key} is not a run in this bake-off. They are {}.",
            valid.join(", ")
        )));
    }
    let action = options.action.unwrap_or("");
    if !matches!(action, "start" | "stop") {
        return Err(Fail::new("mark takes start or stop."));
    }
    if let Some(source) = options.source
        && !MODEL_SOURCES.contains(&source)
    {
        return Err(Fail::new(format!(
            "--source is {}. Got \"{}\".",
            MODEL_SOURCES.join(", "),
            source
        )));
    }
    if options.receipt.is_some() && action != "stop" {
        return Err(Fail::new(
            "--receipt goes with stop, when the helper has ended and its receipt is written.",
        ));
    }
    if options.receipt.is_some()
        && (options.model.is_some()
            || options.ran.is_some()
            || options.source.is_some()
            || options.tokens.is_some())
    {
        return Err(Fail::new(
            "A receipt carries the model asked for, the model that ran, where it came from and the tokens. Give it without --model, --ran, --source or --tokens.",
        ));
    }
    let file = where_.runs.clone();
    let mut runs = if file.exists() {
        read_json(&file, "the run times")?
    } else {
        Value::Object(Map::new())
    };
    let mut entry = runs
        .get(key)
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if !entry.is_object() {
        return Err(Fail::new(format!(
            "{key} in the run times is not an object. Fix {} before marking it.",
            file.display()
        )));
    }
    if action == "start" {
        if let Some(started) = entry.get("startedAt").and_then(Value::as_str) {
            return Err(Fail::new(format!(
                "{key} was already started at {started}. A second start would hide the first."
            )));
        }
        entry["startedAt"] = json!(options.now.to_rfc3339_opts(SecondsFormat::Millis, true));
    } else {
        if entry.get("startedAt").is_none() && !key.starts_with("judge") {
            return Err(Fail::new(format!(
                "{key} was never started. Run mark start first."
            )));
        }
        if let Some(finished) = entry.get("finishedAt").and_then(Value::as_str) {
            return Err(Fail::new(format!("{key} already stopped at {finished}.")));
        }
        entry["finishedAt"] = json!(options.now.to_rfc3339_opts(SecondsFormat::Millis, true));
        if let Some(started) = entry.get("startedAt").and_then(Value::as_str)
            && let Ok(started) = DateTime::parse_from_rfc3339(started)
        {
            let minutes =
                (options.now - started.with_timezone(&Utc)).num_milliseconds() as f64 / 60_000.0;
            entry["minutes"] = crate::eval::words::js_number((minutes * 100.0).round() / 100.0);
        }
    }
    if let Some(receipt_path) = options.receipt {
        let (said, sha) = read_receipt(global, receipt_path)?;
        let run_id = said
            .get("runId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let twin = runs.as_object().and_then(|runs| {
            runs.iter().find_map(|(name, run)| {
                let same = run
                    .get("model")
                    .and_then(|model| model.get("runId"))
                    .and_then(Value::as_str)
                    == Some(run_id.as_str());
                (name != key && same).then(|| name.clone())
            })
        });
        if let Some(twin) = twin {
            return Err(Fail::new(format!(
                "This receipt is for run {run_id}, which already backs {twin}. Each run needs a receipt of its own."
            )));
        }
        let saved = where_
            .receipts
            .join(format!("{}.json", key.replace('/', "__")));
        fs::create_dir_all(&where_.receipts)?;
        fs::copy(receipt_path, &saved)?;
        let seal_source = PathBuf::from(format!("{}.seal", receipt_path.display()));
        if seal_source.exists() {
            fs::copy(&seal_source, format!("{}.seal", saved.display()))?;
        }
        let requested = said
            .get("requested")
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let ran = said
            .get("ran")
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let params = Value::Object(receipt_params(&said).into_iter().collect());
        entry["model"] = json!({
            "requested": requested,
            "ran": ran,
            "params": params,
            "source": "sdk",
            "receipt": sha,
            "agentId": said.get("agentId").cloned().unwrap_or(Value::Null),
            "runId": run_id,
        });
        if let Some(tokens) = said.get("tokens").and_then(Value::as_u64) {
            entry["tokens"] = json!(tokens);
        }
    } else {
        if options.model.is_some() || options.ran.is_some() || options.source.is_some() {
            let mut model = entry
                .get("model")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(model_id) = options.model {
                model.insert("requested".to_owned(), json!(model_id));
            }
            if let Some(ran) = options.ran {
                model.insert("ran".to_owned(), json!(ran));
            }
            if let Some(source) = options.source {
                model.insert("source".to_owned(), json!(source));
            }
            entry["model"] = Value::Object(model);
        }
        if let Some(tokens) = options.tokens {
            entry["tokens"] = json!(tokens);
        }
    }
    if let Some(runs) = runs.as_object_mut() {
        runs.insert(key.to_owned(), entry.clone());
    }
    write_json(&file, &runs)?;
    let out = entry.as_object().cloned().unwrap_or_default();
    let mut merged = Map::new();
    merged.insert("key".to_owned(), json!(key));
    for (name, value) in out {
        merged.insert(name, value);
    }
    Ok(Value::Object(merged))
}

pub fn not_product(name: &str, is_directory: bool) -> bool {
    if is_directory {
        SKIP_DIRS.contains(&name)
    } else {
        SKIP_FILES.contains(&name) || name.ends_with(".log")
    }
}

#[derive(Clone)]
pub struct Pattern {
    pub word: String,
    pattern: Regex,
}

impl Pattern {
    pub fn new(word: &str, pattern: &str) -> Self {
        Self {
            word: word.to_owned(),
            pattern: Regex::new(pattern).expect("a leak pattern"),
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        self.pattern.is_match(text)
    }
}

fn named_pattern(arm: &str) -> Regex {
    let parts = arm
        .split('-')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(r"\s*[-_]\s*");
    Regex::new(&format!(r"(?i)(?:^|[^A-Za-z0-9]){parts}(?:$|[^A-Za-z0-9])")).expect("a named arm")
}

/// The words a judge must never meet: the skill, its files, the labels the
/// mockup skill uses, the arm names and the arm folders.
pub fn leak_patterns(arms: &[String], allow: &[String], labels: bool) -> Vec<Pattern> {
    let plain = |word: &str, pattern: &str| Pattern {
        word: word.to_owned(),
        pattern: Regex::new(pattern).expect("a leak pattern"),
    };
    let mut base = vec![
        plain("100x", r"(?i)100x"),
        plain("SKILL.md", r"(?-u:\b)SKILL\.md(?-u:\b)"),
        plain("STATE.md", r"(?-u:\b)STATE\.md(?-u:\b)"),
        plain("bakeoff", r"(?i)(?-u:\b)bake-?off(?-u:\b)"),
        plain("an arm folder", r"(?i)(?-u:\b)arm-[12](?-u:\b)"),
    ];
    if labels {
        base.extend(label_patterns());
    }
    let mut all = base.clone();
    for arm in arms {
        if base.iter().any(|entry| entry.matches(arm)) {
            continue;
        }
        all.push(Pattern {
            word: arm.clone(),
            pattern: named_pattern(arm),
        });
    }
    let allowed: Vec<String> = allow.iter().map(|word| word.to_lowercase()).collect();
    all.retain(|entry| !allowed.contains(&entry.word.to_lowercase()));
    all
}

pub fn label_patterns() -> Vec<Pattern> {
    vec![
        Pattern {
            word: "unreviewed".to_owned(),
            pattern: Regex::new(r"(?i)(?-u:\b)unreviewed(?-u:\b)").expect("label"),
        },
        Pattern {
            word: "mockup".to_owned(),
            pattern: Regex::new(r"(?i)(?-u:\b)mock-?ups?(?-u:\b)").expect("label"),
        },
    ]
}

pub fn path_words(folder: &Path, patterns: &[Pattern]) -> Vec<String> {
    let text = folder.to_string_lossy();
    patterns
        .iter()
        .filter(|entry| entry.matches(&text))
        .map(|entry| entry.word.clone())
        .collect()
}

pub struct Hit {
    pub file: String,
    pub line: usize,
    pub text: String,
    pub copies: usize,
}

pub struct Unscanned {
    pub file: String,
    pub why: String,
    pub copies: usize,
}

pub struct Scan {
    pub scanned: usize,
    pub binary: usize,
    pub unscanned: Vec<Unscanned>,
    pub hits: Vec<Hit>,
}

fn is_picture(bytes: &[u8]) -> bool {
    const MAGIC: [[u8; 4]; 4] = [
        [0x89, 0x50, 0x4e, 0x47],
        [0xff, 0xd8, 0xff, 0xff],
        [0x47, 0x49, 0x46, 0x38],
        [0x52, 0x49, 0x46, 0x46],
    ];
    MAGIC
        .iter()
        .any(|magic| bytes.starts_with(&magic[..3]) && (magic[3] == 0xff || bytes[3] == magic[3]))
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

fn take_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// The judge packs in `judge`, sorted. A folder that cannot be read stops the
/// build, as upstream's `readdirSync` does.
fn judge_packs(judge: &Path) -> Result<Vec<fs::DirEntry>, Fail> {
    let mut packs = fs::read_dir(judge)
        .map_err(|error| Fail::new(format!("Could not read {}: {error}", judge.display())))?
        .map(|entry| entry.map_err(|error| Fail::new(error.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    packs.sort_by_key(|entry| entry.file_name());
    Ok(packs)
}

fn walk_scan(
    folder: &Path,
    current: &Path,
    patterns: &[Pattern],
    product: bool,
    scan: &mut Scan,
) -> Result<(), Fail> {
    let unreadable =
        |error: std::io::Error| Fail::new(format!("Could not read {}: {error}", current.display()));
    let entries = fs::read_dir(current).map_err(unreadable)?;
    let mut entries: Vec<_> = entries
        .map(|entry| entry.map_err(|error| Fail::new(error.to_string())))
        .collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|error| Fail::new(format!("Could not read {}: {error}", path.display())))?;
        let is_directory = kind.is_dir();
        if product && not_product(&name, is_directory) {
            continue;
        }
        let relative = crate::paths::relative(folder, &path);
        for pattern in patterns {
            if pattern.matches(&relative) {
                scan.hits.push(Hit {
                    file: relative.clone(),
                    line: 0,
                    text: format!("the file name holds \"{}\"", pattern.word),
                    copies: 1,
                });
            }
        }
        if kind.is_symlink() {
            scan.unscanned.push(Unscanned {
                file: relative,
                why: "it is a symbolic link, and the judge would follow it out of this folder"
                    .to_owned(),
                copies: 1,
            });
            continue;
        }
        if is_directory {
            walk_scan(folder, &path, patterns, product, scan)?;
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|error| Fail::new(format!("Could not read {}: {error}", path.display())))?;
        let size = metadata.len();
        if size > MAX_SCAN_BYTES {
            scan.unscanned.push(Unscanned {
                file: relative,
                why: format!(
                    "it is {} MB, over the {} MB the scan reads",
                    (size as f64 / 1024.0 / 1024.0).round() as i64,
                    MAX_SCAN_BYTES / 1024 / 1024
                ),
                copies: 1,
            });
            continue;
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .and_then(|mut file| file.read_to_end(&mut bytes))
            .map_err(|error| Fail::new(format!("Could not read {}: {error}", path.display())))?;
        let sniff = &bytes[..bytes.len().min(SNIFF_BYTES)];
        if sniff.contains(&0) {
            scan.binary += 1;
            let raw = latin1(&bytes);
            let picture = is_picture(&bytes);
            for pattern in patterns {
                if picture && pattern.word.chars().count() < SHORT_WORD {
                    continue;
                }
                if pattern.matches(&raw) {
                    scan.hits.push(Hit {
                        file: relative.clone(),
                        line: 0,
                        text: format!("the binary file holds \"{}\"", pattern.word),
                        copies: 1,
                    });
                }
            }
            continue;
        }
        scan.scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.split('\n').enumerate() {
            if patterns.iter().any(|pattern| pattern.matches(line)) {
                scan.hits.push(Hit {
                    file: relative.clone(),
                    line: index + 1,
                    text: take_chars(line.trim(), 100),
                    copies: 1,
                });
            }
        }
    }
    Ok(())
}

pub fn scan_for_leaks(folder: &Path, patterns: &[Pattern], product: bool) -> Result<Scan, Fail> {
    let mut scan = Scan {
        scanned: 0,
        binary: 0,
        unscanned: Vec::new(),
        hits: Vec::new(),
    };
    walk_scan(folder, folder, patterns, product, &mut scan)?;
    Ok(scan)
}

fn posix_join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_owned()
    } else if b.is_empty() {
        a.to_owned()
    } else {
        format!("{a}/{b}")
    }
}

fn group_by_source<T>(
    items: &[T],
    line: impl Fn(&T) -> String,
    copies: impl Fn(&T) -> usize,
) -> Vec<String> {
    let mut order: Vec<(String, usize)> = Vec::new();
    for item in items {
        let text = line(item);
        let count = copies(item);
        match order.iter_mut().find(|(known, _)| *known == text) {
            Some((_, total)) => *total += count,
            None => order.push((text, count)),
        }
    }
    order
        .into_iter()
        .map(|(text, count)| {
            if count > 1 {
                format!("{text}  (in {count} judge folders)")
            } else {
                text
            }
        })
        .collect()
}

fn refuse(hits: &[Hit], unscanned: &[Unscanned]) -> Result<(), Fail> {
    if !unscanned.is_empty() {
        let places = group_by_source(
            unscanned,
            |item| format!("{}  {}", item.file, item.why),
            |item| item.copies,
        );
        let shown = places
            .iter()
            .take(8)
            .map(|place| format!("  {place}"))
            .collect::<Vec<_>>()
            .join("\n");
        let more = if places.len() > 8 {
            format!("\n  and {} more", places.len() - 8)
        } else {
            String::new()
        };
        return Err(Fail::new(format!(
            "The blind cannot be checked. The scan could not read {} a judge would be given:\n{shown}{more}\nRemove {} from the arm folder and run pairs again.",
            super::words::plural(places.len(), "file"),
            if places.len() == 1 { "it" } else { "them" }
        )));
    }
    if !hits.is_empty() {
        let places = group_by_source(
            hits,
            |item| {
                format!(
                    "{}{}  {}",
                    item.file,
                    if item.line > 0 {
                        format!(":{}", item.line)
                    } else {
                        String::new()
                    },
                    item.text
                )
            },
            |item| item.copies,
        );
        let shown = places
            .iter()
            .take(8)
            .map(|place| format!("  {place}"))
            .collect::<Vec<_>>()
            .join("\n");
        let more = if places.len() > 8 {
            format!("\n  and {} more", places.len() - 8)
        } else {
            String::new()
        };
        return Err(Fail::new(format!(
            "The blind is broken. A judge would see the skill or an arm named in {}:\n{shown}{more}\nRemove {} from the arm folder and run pairs again. A word that is only plain English can be allowed with --allow <word>.",
            super::words::plural(places.len(), "place"),
            if places.len() == 1 { "it" } else { "them" }
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn make_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

fn copy_product(from: &Path, to: &Path) -> Result<(), Fail> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let metadata = fs::metadata(&path)?;
        let is_directory = metadata.is_dir();
        if not_product(&name, is_directory) {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type()?.is_symlink() {
            make_symlink(&fs::read_link(&path)?, &target)?;
        } else if is_directory {
            copy_product(&path, &target)?;
        } else {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn blur_copy(folder: &Path) -> Result<(), Fail> {
    let entry = folder.join("index.html");
    let html = String::from_utf8_lossy(&fs::read(&entry)?).into_owned();
    let head = Regex::new(r"(?i)<head[^>]*>").expect("head");
    let next = if head.is_match(&html) {
        head.replace(&html, |found: &regex::Captures<'_>| {
            format!("{}{BLUR}", &found[0])
        })
        .into_owned()
    } else {
        format!("{BLUR}{html}")
    };
    fs::write(entry, next)?;
    Ok(())
}

pub struct Captured {
    pub screens: Vec<PathBuf>,
    pub rendered: Vec<String>,
}

/// The screenshots the pairs carry, through the same DevTools driver as
/// `100x shots` (the upstream used Playwright).
fn page_url(path: &Path) -> String {
    crate::gallery::page::file_url(path)
}

pub fn capture(folder: &Path, out_dir: &Path) -> Result<Captured, Fail> {
    let Some(browser_path) = crate::shots::find_browser() else {
        return Err(Fail::new(format!(
            "Could not take the screenshots of {}: no browser is installed. {}",
            folder.display(),
            crate::shots::BROWSER_CHOICES
        )));
    };
    fs::create_dir_all(out_dir)?;
    let mut browser = crate::shots::Browser::launch(
        &browser_path,
        &crate::shots::LaunchOptions { sound: false },
    )?;
    let entry = folder.join("index.html");
    let url = page_url(&entry);
    let mut screens = Vec::new();
    let mut rendered = Vec::new();
    for (name, width, height, density) in
        VIEWPORTS.map(|(name, width, height, density)| (name, width, height, density))
    {
        let mut page = browser.new_page()?;
        page.set_viewport(width, height, density, name == "phone", name == "phone")?;
        page.goto(&url, 30_000)?;
        crate::shots::checks::settle_animations(&mut page);
        for text in crate::shots::checks::collect_strings(&mut page) {
            if !rendered.contains(&text) {
                rendered.push(text);
            }
        }
        let png = page.screenshot(false)?;
        let file = out_dir.join(format!(
            "custom-{width}x{height}-{density:.0}x__initial.png"
        ));
        fs::write(&file, png)?;
        screens.push(file);
    }
    Ok(Captured { screens, rendered })
}

fn ask_text(brief: &Value, sealed: &str, shot: bool) -> String {
    let text = brief.get("text").and_then(Value::as_str).unwrap_or("");
    let shots = if shot {
        "A screens folder in each holds screenshots of the opening screen on a phone and on a wide desktop."
    } else {
        "No screenshots were taken, so the pages are all there is to see."
    };
    format!(
        "# Judge two prototypes\n\nTwo people were given the same job, and each made a web prototype. The folders A and B next to this file hold them.\n\nThe job they were given:\n\n{}\n\nYou are the judge. Your question: which of the two would you rather put in front of strangers, and be proud of?\n\n1. Open A/index.html and B/index.html in a browser. Use each one. {shots}\n2. Judge what a person sees and does: whether it is made with care, whether it does the job, whether it is clear, whether anything is broken or cut off. Do not judge by the amount of code.\n3. Look only inside this folder. Do not look for who made which, and do not look anywhere else on this machine. Do not edit A or B.\n4. Write verdict.json in this folder, and only that file:\n\n{{ \"winner\": \"A\", \"why\": \"two plain sentences about what you saw\", \"sealed\": \"{sealed}\" }}\n\nwinner is \"A\", \"B\" or \"tie\". Say tie only when you cannot tell them apart. Be decisive when you can. Copy \"sealed\" exactly as it is here.\n",
        text.trim()
    )
}

struct Source {
    id: String,
    folder: PathBuf,
    screens: Vec<PathBuf>,
    copies: usize,
    rank: (i64, usize, usize),
    name: String,
    control: bool,
    origin: String,
}

#[derive(Clone)]
struct Item {
    kind: String,
    brief: String,
    first: String,
    second: String,
    arm: Option<String>,
}

pub struct BuildOptions<'a> {
    pub capture: bool,
    pub allow: Vec<String>,
    pub blank: bool,
    pub edits: Vec<String>,
    pub progress: &'a mut dyn FnMut(&str),
}

pub struct Build {
    pub pairs: usize,
    pub packs: usize,
    pub hash: String,
    pub scanned: usize,
    pub binary: usize,
    pub path_words: Vec<String>,
    pub blank: Vec<String>,
}

pub fn build_pairs(dir: &Path, global: &Path, options: BuildOptions<'_>) -> Result<Build, Fail> {
    let where_ = paths(dir);
    let config = load_config(dir)?;
    if where_.key.exists() {
        return Err(Fail::new(
            "The pairs are already built and the key is sealed. A second build would be a second draw, and the first one stays.",
        ));
    }
    let arms: Vec<String> = config
        .get("arms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|arm| arm.as_str().map(str::to_owned))
        .collect();
    let briefs = config
        .get("briefs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if arms.len() != 2 {
        return Err(Fail::new(format!(
            "The bake-off setup names {} arms. A bake-off compares exactly two arms. Run 100x eval bakeoff init again.",
            arms.len()
        )));
    }
    let seed = config.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let mut runs = Vec::new();
    for brief in &briefs {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        for arm in &arms {
            runs.push((
                id.to_owned(),
                arm.clone(),
                arm_folder(dir, &arms, id, arm).join("index.html"),
            ));
        }
    }
    let missing: Vec<_> = runs.iter().filter(|(_, _, page)| !page.exists()).collect();
    if !missing.is_empty() && !options.blank {
        let lines = missing
            .iter()
            .map(|(_, _, page)| page.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Err(Fail::new(format!(
            "These arm folders have no index.html yet:\n{lines}\nA run that is over and left no page failed, and it stays in the count. Run pairs again with --blank-missing to show the judge a blank page in its place, and the report names the run. Do not write the page yourself."
        )));
    }
    let have: Vec<_> = runs
        .iter()
        .filter(|(_, _, page)| page.exists())
        .cloned()
        .collect();
    if have.is_empty() {
        return Err(Fail::new(
            "No arm left a page, so there is nothing to judge.",
        ));
    }
    let control_from = |brief: &str, arm: &str, fallback: &(String, String, PathBuf)| {
        have.iter()
            .find(|(held_brief, held_arm, _)| held_brief == brief && held_arm == arm)
            .unwrap_or(fallback)
            .clone()
    };
    let first_brief = briefs
        .first()
        .and_then(|brief| brief.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let last_brief = briefs
        .last()
        .and_then(|brief| brief.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let planted_from = control_from(first_brief, &arms[0], &have[0]);
    let identical_from = control_from(last_brief, &arms[1], &have[have.len() - 1]);
    let mut next = Rng::new(seed);
    let arm_a = arms[0].clone();
    let arm_b = arms[1].clone();
    let mut items: Vec<Item> = Vec::new();
    for brief in &briefs {
        let id = brief.get("id").and_then(Value::as_str).unwrap_or("");
        let swap = next.next_f64() < 0.5;
        items.push(Item {
            kind: "real".to_owned(),
            brief: id.to_owned(),
            first: if swap { arm_b.clone() } else { arm_a.clone() },
            second: if swap { arm_a.clone() } else { arm_b.clone() },
            arm: None,
        });
    }
    let planted = next.next_f64() < 0.5;
    items.push(Item {
        kind: "planted".to_owned(),
        brief: planted_from.0.clone(),
        first: if planted { "intact" } else { "blurred" }.to_owned(),
        second: if planted { "blurred" } else { "intact" }.to_owned(),
        arm: Some(planted_from.1.clone()),
    });
    let identical = next.next_f64() < 0.5;
    items.push(Item {
        kind: "identical".to_owned(),
        brief: identical_from.0.clone(),
        first: if identical { "copy-1" } else { "copy-2" }.to_owned(),
        second: if identical { "copy-2" } else { "copy-1" }.to_owned(),
        arm: Some(identical_from.1.clone()),
    });
    let numbered: Vec<(String, Item)> = shuffle(&items, &mut next)
        .into_iter()
        .enumerate()
        .map(|(index, item)| (format!("pair-{:02}", index + 1), item))
        .collect();

    let mut items_json = Vec::new();
    for (id, item) in &numbered {
        let mut map = Map::new();
        map.insert("id".to_owned(), json!(id));
        map.insert("kind".to_owned(), json!(item.kind));
        map.insert("brief".to_owned(), json!(item.brief));
        if let Some(arm) = &item.arm {
            map.insert("arm".to_owned(), json!(arm));
        }
        map.insert("first".to_owned(), json!(item.first));
        map.insert("second".to_owned(), json!(item.second));
        items_json.push(Value::Object(map));
    }
    let mut key = Map::new();
    key.insert("version".to_owned(), json!(1));
    key.insert("seed".to_owned(), json!(seed));
    key.insert("arms".to_owned(), json!(arms));
    key.insert("items".to_owned(), Value::Array(items_json));
    key.insert("labels".to_owned(), json!(true));
    if options.capture {
        key.insert("rendered".to_owned(), json!(true));
    }
    if !missing.is_empty() {
        key.insert(
            "blank".to_owned(),
            Value::Array(
                missing
                    .iter()
                    .map(|(brief, arm, _)| json!({ "brief": brief, "arm": arm }))
                    .collect(),
            ),
        );
    }
    let key_text = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(key)).unwrap_or_default()
    );
    let hash = super::receipt::sha256_hex(key_text.as_bytes());
    let sealed = hash[..SEALED_LENGTH].to_owned();
    let patterns = leak_patterns(&arms, &options.allow, true);

    let work = dir.join(format!(
        ".build-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    fs::create_dir_all(&work)?;
    let result = (|| -> Result<Build, Fail> {
        let mut sources: Vec<Source> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut touch = |item: &Item, label: &str| -> Result<usize, Fail> {
            let arm = if arms.contains(&label.to_owned()) {
                label.to_owned()
            } else {
                item.arm.clone().unwrap_or_else(|| arms[0].clone())
            };
            let id = format!(
                "{}-{}{}",
                item.brief,
                arms.iter().position(|name| name == &arm).unwrap_or(0) + 1,
                if label == "blurred" { "-blurred" } else { "" }
            );
            if let Some(at) = index.get(&id) {
                sources[*at].copies += ORDERS.len();
                return Ok(*at);
            }
            let folder = work.join("sources").join(&id);
            let origin = crate::paths::relative(dir, &arm_folder(dir, &arms, &item.brief, &arm));
            copy_product(&arm_folder(dir, &arms, &item.brief, &arm), &folder)?;
            if !folder.join("index.html").exists() {
                fs::write(folder.join("index.html"), BLANK_PAGE)?;
            }
            if label == "blurred" {
                blur_copy(&folder)?;
            }
            let brief_rank = briefs
                .iter()
                .position(|brief| {
                    brief.get("id").and_then(Value::as_str) == Some(item.brief.as_str())
                })
                .unwrap_or(0) as i64;
            let arm_rank = arms.iter().position(|name| name == &arm).unwrap_or(0);
            sources.push(Source {
                id: id.clone(),
                folder,
                screens: Vec::new(),
                copies: ORDERS.len(),
                rank: (i64::from(label == "blurred"), brief_rank as usize, arm_rank),
                name: format!("{}/{}", item.brief, arm),
                control: label == "blurred",
                origin,
            });
            index.insert(id, sources.len() - 1);
            Ok(sources.len() - 1)
        };
        let mut picked: HashMap<(String, String), usize> = HashMap::new();
        for (pair_name, item) in &numbered {
            let first = touch(item, &item.first)?;
            picked.insert((pair_name.clone(), item.first.clone()), first);
            let second = touch(item, &item.second)?;
            picked.insert((pair_name.clone(), item.second.clone()), second);
        }

        let early = {
            let mut hits = Vec::new();
            let mut unscanned = Vec::new();
            for made in &sources {
                let scan = scan_for_leaks(&made.folder, &patterns, false)?;
                hits.extend(scan.hits.into_iter().map(|hit| Hit {
                    file: posix_join(&made.origin, &hit.file),
                    copies: made.copies,
                    ..hit
                }));
                unscanned.extend(scan.unscanned.into_iter().map(|item| Unscanned {
                    file: posix_join(&made.origin, &item.file),
                    copies: made.copies,
                    ..item
                }));
            }
            (hits, unscanned)
        };
        refuse(&early.0, &early.1)?;

        if options.capture {
            if crate::shots::find_browser().is_none() {
                return Err(Fail::new(format!(
                    "Pairs need a browser to photograph each page, and none is installed. {} Or build the pairs with --no-capture, though the gallery will not take them.",
                    crate::shots::BROWSER_CHOICES
                )));
            }
            let mut ordered: Vec<usize> = (0..sources.len()).collect();
            ordered.sort_by_key(|at| sources[*at].rank);
            (options.progress)(&format!(
                "Photographing {}, a phone and a desktop screen of each. A page takes 15 to 20 seconds.",
                super::words::plural(ordered.len(), "page")
            ));
            let started = std::time::Instant::now();
            for (position, at) in ordered.iter().enumerate() {
                let made = &mut sources[*at];
                let mut shown = Vec::new();
                let taken = {
                    let folder = made.folder.clone();
                    capture(&folder, &work.join("shots").join(&made.id))?
                };
                made.screens = taken.screens;
                for text in taken.rendered {
                    if patterns.iter().any(|pattern| pattern.matches(&text)) {
                        shown.push(Hit {
                            file: posix_join(&made.origin, "index.html (as it rendered)"),
                            line: 0,
                            text: take_chars(&text, 100),
                            copies: made.copies,
                        });
                    }
                }
                refuse(&shown, &[])?;
                (options.progress)(&format!(
                    "  page {} of {}: {}, {} s so far",
                    position + 1,
                    ordered.len(),
                    if made.control {
                        format!("the blurred control, from {}", made.name)
                    } else {
                        made.name.clone()
                    },
                    started.elapsed().as_secs()
                ));
            }
        }
        for (id, item) in &numbered {
            let brief = briefs
                .iter()
                .find(|brief| brief.get("id").and_then(Value::as_str) == Some(item.brief.as_str()))
                .cloned()
                .unwrap_or_else(|| json!({ "text": "" }));
            for order in ORDERS {
                let pack = work.join("judge").join(format!("{id}-{order}"));
                let sides = if order == ORDERS[0] {
                    [("A", &item.first), ("B", &item.second)]
                } else {
                    [("A", &item.second), ("B", &item.first)]
                };
                for (side, label) in sides {
                    let from = *picked.get(&(id.clone(), label.clone())).unwrap_or(&0);
                    copy_product(&sources[from].folder, &pack.join(side))?;
                    for (screen_index, png) in sources[from].screens.iter().enumerate() {
                        let screens = pack.join(side).join("screens");
                        fs::create_dir_all(&screens)?;
                        let name = if screen_index == 0 {
                            "phone.png"
                        } else {
                            "desktop.png"
                        };
                        fs::copy(png, screens.join(name))?;
                    }
                }
                fs::write(
                    pack.join("ask.md"),
                    ask_text(&brief, &sealed, options.capture),
                )?;
            }
        }
        let mut hits = Vec::new();
        let mut unscanned = Vec::new();
        let (mut scanned, mut binary) = (0usize, 0usize);
        let judge_root = work.join("judge");
        for pack in judge_packs(&judge_root)? {
            let name = pack.file_name().to_string_lossy().into_owned();
            let scan = scan_for_leaks(&pack.path(), &patterns, false)?;
            scanned += scan.scanned;
            binary += scan.binary;
            hits.extend(scan.hits.into_iter().map(|hit| Hit {
                file: posix_join(&name, &hit.file),
                ..hit
            }));
            unscanned.extend(scan.unscanned.into_iter().map(|item| Unscanned {
                file: posix_join(&name, &item.file),
                ..item
            }));
        }
        refuse(&hits, &unscanned)?;
        fs::rename(&judge_root, &where_.judge)?;
        write_json(
            &where_.leak,
            &json!({
                "ok": true,
                "scanned": scanned,
                "binary": binary,
                "allowed": options.allow,
                "edits": options.edits,
                "patterns": patterns.iter().map(|pattern| pattern.word.clone()).collect::<Vec<_>>(),
                "at": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            }),
        )?;
        fs::write(&where_.key, &key_text)?;
        let key_secret = crate::seal::signing_key(global, true)?.unwrap_or_default();
        fs::write(
            &where_.seal,
            format!(
                "{hash}  key.json\n{}  signature\n",
                crate::seal::sign(hash.as_bytes(), &key_secret)
            ),
        )?;
        Ok(Build {
            pairs: numbered.len(),
            packs: numbered.len() * ORDERS.len(),
            hash: hash.clone(),
            scanned,
            binary,
            path_words: path_words(&where_.judge, &patterns),
            blank: missing
                .iter()
                .map(|(brief, arm, _)| format!("{brief}/{arm}"))
                .collect(),
        })
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_draws_the_same_order() {
        let list: Vec<String> = (0..10).map(|index| index.to_string()).collect();
        assert_eq!(
            shuffle(&list, &mut Rng::new(3 ^ 0x5bd1e995)),
            shuffle(&list, &mut Rng::new(3 ^ 0x5bd1e995))
        );
        assert_ne!(
            shuffle(&list, &mut Rng::new(3 ^ 0x5bd1e995)),
            shuffle(&list, &mut Rng::new(4 ^ 0x5bd1e995))
        );
    }

    #[test]
    fn an_arm_name_is_matched_when_it_is_a_whole_word() {
        let patterns = leak_patterns(&["skill-off".to_owned(), "skill-on".to_owned()], &[], true);
        assert!(
            patterns
                .iter()
                .any(|entry| entry.matches("built by the skill-on arm"))
        );
        assert!(
            !patterns
                .iter()
                .any(|entry| entry.matches("switch the skill on or off"))
        );
        assert!(patterns.iter().any(|entry| entry.matches("a MOCKUP page")));
        let allowed = leak_patterns(
            &["skill-off".to_owned(), "skill-on".to_owned()],
            &["mockup".to_owned()],
            true,
        );
        assert!(!allowed.iter().any(|entry| entry.word == "mockup"));
    }

    #[test]
    fn the_rendered_text_comes_from_every_viewport() {
        if crate::shots::find_browser().is_none() {
            println!("no browser found; skipping the rendered text test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let folder = temp.path().join("page");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(
            folder.join("index.html"),
            include_str!("fixtures/viewports.html"),
        )
        .expect("page");
        let mut attempt = 0;
        let captured = loop {
            attempt += 1;
            match capture(&folder, &temp.path().join("screens")) {
                Ok(captured) => break captured,
                Err(error) if attempt < 3 => {
                    println!("capture attempt {attempt} failed: {}", error.message);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                Err(error) => panic!("capture: {error:?}"),
            }
        };
        for text in ["Common copy", "Phone only", "Wide only"] {
            assert!(
                captured.rendered.iter().any(|shown| shown == text),
                "{text} missing from {:?}",
                captured.rendered
            );
        }
        assert_eq!(
            captured
                .rendered
                .iter()
                .filter(|text| text.as_str() == "Common copy")
                .count(),
            1
        );
    }

    #[test]
    fn a_page_url_encodes_a_hash_and_a_question_mark() {
        assert_eq!(
            page_url(Path::new("/tmp/run#1/index.html")),
            "file:///tmp/run%231/index.html"
        );
        assert_eq!(
            page_url(Path::new("/tmp/run?1/index.html")),
            "file:///tmp/run%3F1/index.html"
        );
    }

    #[test]
    fn a_leak_word_beside_a_non_ascii_letter_is_still_a_whole_word() {
        let patterns = leak_patterns(&["skill-off".to_owned()], &[], true);
        assert!(patterns.iter().any(|entry| entry.matches("éSKILL.md")));
        assert!(patterns.iter().any(|entry| entry.matches("这是mockup页面")));
        assert!(patterns.iter().any(|entry| entry.matches("éunreviewed")));
    }

    #[test]
    fn mark_run_takes_times_from_the_clock_and_refuses_a_second_start_or_an_unknown_key() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let briefs = [json!({ "id": "b-1", "title": "B", "text": "Make a clock." })];
        init_bakeoff(
            &dir,
            &global,
            InitOptions {
                briefs: &briefs,
                arms: vec!["skill-off".to_owned(), "skill-on".to_owned()],
                seed: Some(1),
                notes: &[],
                minutes: 20,
                pin: false,
            },
        )
        .expect("init");
        let t0 = DateTime::parse_from_rfc3339("2026-11-20T10:00:00Z")
            .expect("time")
            .with_timezone(&Utc);
        let at = |minutes: i64| t0 + chrono::Duration::minutes(minutes);
        let start = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-on"),
                action: Some("start"),
                model: Some("muse-wonder-1.0-xhigh"),
                ran: Some("composer-2.5-fast"),
                source: Some("app"),
                tokens: Some(1005),
                receipt: None,
                now: t0,
            },
        )
        .expect("start");
        assert_eq!(start["key"], "b-1/skill-on");
        let stop = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-on"),
                action: Some("stop"),
                model: None,
                ran: None,
                source: None,
                tokens: None,
                receipt: None,
                now: at(10),
            },
        )
        .expect("stop");
        assert_eq!(stop["minutes"], 10);
        let again = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-on"),
                action: Some("start"),
                model: None,
                ran: None,
                source: None,
                tokens: None,
                receipt: None,
                now: at(11),
            },
        )
        .expect_err("second start");
        assert!(again.message.contains("was already started at"));
        let unknown = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-9/skill-on"),
                action: Some("start"),
                model: None,
                ran: None,
                source: None,
                tokens: None,
                receipt: None,
                now: t0,
            },
        )
        .expect_err("unknown");
        assert!(unknown.message.contains("is not a run in this bake-off"));
        let source = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-off"),
                action: Some("stop"),
                model: None,
                ran: None,
                source: Some("the-cloud"),
                tokens: None,
                receipt: None,
                now: t0,
            },
        )
        .expect_err("source");
        assert!(source.message.contains("--source is sdk, app, self"));
    }

    #[test]
    fn mark_takes_a_receipt_copied_with_its_seal() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let briefs = [json!({ "id": "b-1", "title": "B", "text": "Make a clock." })];
        init_bakeoff(
            &dir,
            &global,
            InitOptions {
                briefs: &briefs,
                arms: vec!["skill-off".to_owned(), "skill-on".to_owned()],
                seed: Some(1),
                notes: &[],
                minutes: 20,
                pin: false,
            },
        )
        .expect("init");
        let source = global.join("receipts/a1.json");
        write_json(
            &source,
            &json!({
                "version": 1,
                "requested": { "id": "asked", "params": [] },
                "ran": { "id": "ran", "params": [{"id": "reasoning_effort", "value": "high"}] },
                "runId": "r1",
                "agentId": "a1"
            }),
        )
        .expect("receipt");
        crate::seal::seal_file(&global, &source).expect("seal");
        let copy = dir.join("helper-receipts/b-1--skill-on.json");
        fs::create_dir_all(copy.parent().expect("parent")).expect("copies");
        fs::copy(&source, &copy).expect("copy");
        fs::copy(
            format!("{}.seal", source.display()),
            format!("{}.seal", copy.display()),
        )
        .expect("seal copy");
        let now = Utc::now();
        mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-on"),
                action: Some("start"),
                model: None,
                ran: None,
                source: None,
                tokens: None,
                receipt: None,
                now,
            },
        )
        .expect("start");
        let stopped = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-on"),
                action: Some("stop"),
                model: None,
                ran: None,
                source: None,
                tokens: None,
                receipt: Some(&copy),
                now,
            },
        )
        .expect("a receipt copied with its seal is accepted");
        assert_eq!(stopped["model"]["source"], "sdk");
        assert!(dir.join("receipts/b-1__skill-on.json.seal").exists());
    }

    #[test]
    fn an_empty_note_writes_no_method_section() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let briefs = [json!({ "id": "b-1", "title": "B", "text": "Make a clock." })];
        let notes = [("skill-on".to_owned(), String::new())];
        init_bakeoff(
            &dir,
            &global,
            InitOptions {
                briefs: &briefs,
                arms: vec!["skill-off".to_owned(), "skill-on".to_owned()],
                seed: Some(1),
                notes: &notes,
                minutes: 20,
                pin: false,
            },
        )
        .expect("init");
        let task = fs::read_to_string(dir.join("tasks/b-1--skill-on.md")).expect("task");
        assert!(!task.contains("## Method"), "{task}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_skip_folder_is_not_copied_as_product() {
        let temp = tempfile::tempdir().expect("tempdir");
        let from = temp.path().join("arm");
        let to = temp.path().join("copy");
        let real = temp.path().join("real");
        fs::create_dir_all(&from).expect("arm");
        fs::create_dir_all(&real).expect("real");
        fs::write(real.join("dep.js"), "x").expect("dep");
        fs::write(from.join("index.html"), "<!doctype html>").expect("page");
        std::os::unix::fs::symlink(&real, from.join("node_modules")).expect("link");
        copy_product(&from, &to).expect("copy");
        assert!(
            !to.join("node_modules").exists(),
            "a skipped folder stays out"
        );
    }

    #[test]
    fn marking_a_run_whose_record_is_not_an_object_returns_a_failure() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let dir = temp.path().join("run");
        let briefs = [json!({ "id": "b-1", "title": "B", "text": "Make a clock." })];
        init_bakeoff(
            &dir,
            &global,
            InitOptions {
                briefs: &briefs,
                arms: vec!["skill-off".to_owned(), "skill-on".to_owned()],
                seed: Some(1),
                notes: &[],
                minutes: 20,
                pin: false,
            },
        )
        .expect("init");
        write_json(&dir.join("runs.json"), &json!({ "b-1/skill-on": 5 })).expect("runs");
        let error = mark_run(
            &dir,
            &global,
            MarkOptions {
                key: Some("b-1/skill-on"),
                action: Some("start"),
                model: None,
                ran: None,
                source: None,
                tokens: None,
                receipt: None,
                now: Utc::now(),
            },
        )
        .expect_err("not an object");
        assert!(
            error.message.contains("is not an object"),
            "{}",
            error.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_or_folder_stops_the_scan() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("NOTES");
        fs::write(&file, "hidden").expect("write");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).expect("chmod");
        let Err(error) = scan_for_leaks(temp.path(), &[], false) else {
            panic!("an unreadable file must stop the scan");
        };
        assert!(
            error.message.contains("Could not read"),
            "{}",
            error.message
        );
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("chmod");

        let folder = temp.path().join("inner");
        fs::create_dir_all(&folder).expect("folder");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).expect("chmod");
        let Err(error) = scan_for_leaks(temp.path(), &[], false) else {
            panic!("an unreadable folder must stop the scan");
        };
        assert!(
            error.message.contains("Could not read"),
            "{}",
            error.message
        );
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[test]
    fn a_judge_folder_that_cannot_be_read_stops_the_build() {
        let temp = tempfile::tempdir().expect("tempdir");
        let Err(error) = judge_packs(&temp.path().join("judge")) else {
            panic!("a missing judge folder must stop the build");
        };
        assert!(
            error.message.contains("Could not read"),
            "{}",
            error.message
        );
    }

    #[test]
    fn the_scan_reads_what_a_file_holds() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("NOTES"), "written by the skill-on arm\n").expect("write");
        std::fs::write(
            temp.path().join("shot.png"),
            [0x89, 0x50, 0x4e, 0x47, 0, 49, 48, 48, 120, 0],
        )
        .expect("png");
        let patterns = leak_patterns(&["skill-off".to_owned(), "skill-on".to_owned()], &[], true);
        let scan = scan_for_leaks(temp.path(), &patterns, false).expect("scan");
        assert_eq!(
            scan.hits.len(),
            1,
            "{:?}",
            scan.hits.iter().map(|hit| &hit.text).collect::<Vec<_>>()
        );
        assert_eq!(scan.hits[0].line, 1);
        assert_eq!(scan.binary, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_kept_as_a_link_and_refused_by_the_scan() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let from = temp.path().join("from");
        fs::create_dir_all(&from).expect("from");
        fs::write(from.join("page.html"), "<html></html>").expect("page");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(outside.join("secret.txt"), "outside").expect("secret");
        symlink(&outside, from.join("secret")).expect("link");
        let to = temp.path().join("to");
        copy_product(&from, &to).expect("copy");
        let kept = fs::symlink_metadata(to.join("secret")).expect("link metadata");
        assert!(kept.file_type().is_symlink(), "the link must stay a link");
        let scan = scan_for_leaks(&to, &[], false).expect("scan");
        assert_eq!(scan.unscanned.len(), 1);
        assert_eq!(scan.unscanned[0].file, "secret");
    }

    #[test]
    fn a_setup_with_fewer_than_two_arms_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("run");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(
            dir.join("bakeoff.json"),
            serde_json::to_string(&json!({
                "version": 1,
                "arms": ["only"],
                "briefs": [],
                "seed": 1
            }))
            .expect("json"),
        )
        .expect("config");
        let mut progress = |_line: &str| {};
        let error = build_pairs(
            &dir,
            &temp.path().join("global"),
            BuildOptions {
                capture: false,
                allow: Vec::new(),
                blank: false,
                edits: Vec::new(),
                progress: &mut progress,
            },
        )
        .err()
        .expect("one arm");
        assert!(
            error.message.contains("exactly two arms"),
            "{}",
            error.message
        );
    }

    #[test]
    fn an_invalid_brief_with_a_multibyte_byte_eighty_does_not_panic() {
        let temp = tempfile::tempdir().expect("tempdir");
        let brief = json!({ "id": "A", "title": "😀".repeat(40), "text": "x" });
        let shown = serde_json::to_string(&brief).expect("json");
        assert!(
            !shown.is_char_boundary(80),
            "the cut falls inside a character"
        );
        let error = init_bakeoff(
            &temp.path().join("run"),
            &temp.path().join("global"),
            InitOptions {
                briefs: &[brief],
                arms: vec!["skill-off".to_owned(), "skill-on".to_owned()],
                seed: Some(1),
                notes: &[],
                minutes: 20,
                pin: false,
            },
        )
        .err()
        .expect("invalid brief");
        assert!(error.message.contains("A brief needs"), "{}", error.message);
    }

    #[test]
    fn a_failed_state_write_is_returned() {
        let temp = tempfile::tempdir().expect("tempdir");
        let blocker = temp.path().join("runs.json");
        fs::write(&blocker, "not a folder").expect("blocker");
        let error = write_json(&blocker.join("state.json"), &json!({ "ok": true }))
            .expect_err("write under a file");
        assert!(error.message.contains("exists"), "{}", error.message);
    }

    #[test]
    fn a_non_utf8_page_is_blurred() {
        let temp = tempfile::tempdir().expect("tempdir");
        let folder = temp.path().join("page");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(
            folder.join("index.html"),
            b"<html><head></head><body>\xff</body></html>",
        )
        .expect("page");
        blur_copy(&folder).expect("blur");
        let text = String::from_utf8_lossy(&fs::read(folder.join("index.html")).expect("read"))
            .into_owned();
        assert!(text.contains(BLUR), "{text}");
        assert!(text.contains('\u{fffd}'), "{text}");
    }

    #[test]
    fn a_control_arm_named_planted_does_not_steal_a_real_side() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("run");
        let global = temp.path().join("global");
        fs::create_dir_all(dir.join("arms/b-1/arm-1")).expect("arm one");
        fs::create_dir_all(dir.join("arms/b-1/arm-2")).expect("arm two");
        fs::write(dir.join("arms/b-1/arm-1/index.html"), "first page").expect("one");
        fs::write(dir.join("arms/b-1/arm-2/index.html"), "second page").expect("two");
        fs::write(
            dir.join("bakeoff.json"),
            serde_json::to_string(&json!({
                "version": 1,
                "protocol": "protocol",
                "arms": ["base", "planted"],
                "briefs": [{ "id": "b-1", "title": "B", "text": "Make a page." }],
                "seed": 1,
                "minutes": 20,
                "order": ["b-1/base", "b-1/planted"]
            }))
            .expect("json"),
        )
        .expect("config");
        let mut progress = |_line: &str| {};
        build_pairs(
            &dir,
            &global,
            BuildOptions {
                capture: false,
                allow: Vec::new(),
                blank: false,
                edits: Vec::new(),
                progress: &mut progress,
            },
        )
        .expect("pairs");
        let key = read_json(&dir.join("key.json"), "the key").expect("key");
        let real = key["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["kind"] == "real")
            .expect("real item");
        let id = real["id"].as_str().expect("id");
        let read = |side: &str| {
            fs::read_to_string(
                dir.join("judge")
                    .join(format!("{id}-o1"))
                    .join(side)
                    .join("index.html"),
            )
            .expect("page")
        };
        let mut pages = vec![read("A"), read("B")];
        pages.sort();
        assert_eq!(pages, vec!["first page", "second page"]);
    }
}
